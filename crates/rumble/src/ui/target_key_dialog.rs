//! The dialog for a key that whispers, shouts, listens or joins (`planning/WP-R14-whisper-and-shout.md`).

use std::collections::BTreeMap;

use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, SharedString, Subscription, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::DialogId;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, IndexPath, WindowExt};

use crate::state::{
    ChannelChoice, KeyCombo, KeyOwner, Roster, RowFilters, RowKind, SavedUser, SettingsStore, ShoutTarget, SpeechTarget, TargetAction, TargetKey,
};
use crate::ui::channel_dialog::{field, hint, indent};
use crate::ui::keystroke_capture::{format_combo, KeystrokeCapture};
use crate::ui::{colors, connection_status, RosterView};

const WIDTH: f32 = 480.0;
/// The list of users scrolls beyond this.
const USERS_HEIGHT: f32 = 160.0;

/// What the dialog begins with.
pub(crate) enum Start {
    New,
    /// The key at this place in `Settings::target_keys`.
    Edit(usize),
    WhisperTo(SavedUser),
    ShoutTo(ChannelChoice),
}

pub(crate) fn open_target_key_dialog(start: Start, roster: Entity<RosterView>, window: &mut Window, cx: &mut App) {
    let title = if matches!(start, Start::Edit(_)) { "Edit key" } else { "Add key" };
    let dialog = cx.new(|cx| TargetKeyDialog::new(start, roster, window, cx));
    let content = dialog.clone();
    let id = window.open_dialog(cx, move |window_dialog, _window, _cx| {
        window_dialog
            .title(title)
            .w(px(WIDTH))
            .overlay_closable(false)
            .child(content.clone())
            // Enter belongs to the fields.
            .on_ok(|_, _window, _cx| false)
    });
    dialog.update(cx, |dialog, _| dialog.id = Some(id));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Whisper,
    Shout,
    Selected,
    Listen,
    Join,
}

impl Kind {
    const ALL: [Self; 5] = [Self::Whisper, Self::Shout, Self::Selected, Self::Listen, Self::Join];

    fn of(action: &TargetAction) -> Self {
        match action {
            TargetAction::Speak(SpeechTarget::Selected) => Self::Selected,
            TargetAction::Speak(SpeechTarget::Users(_)) => Self::Whisper,
            TargetAction::Speak(SpeechTarget::Channel(_)) => Self::Shout,
            TargetAction::Listen(_) => Self::Listen,
            TargetAction::Join(_) => Self::Join,
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Whisper | Self::Shout => "Hold the key and speak, whatever the transmit mode.",
            Self::Selected => "Hold the key and speak to whoever is selected in the list of channels and users.",
            Self::Listen => "Press the key to listen, and again to stop.",
            Self::Join => "Press the key to go there.",
        }
    }
}

impl SearchableListItem for Kind {
    type Value = Self;

    fn title(&self) -> SharedString {
        match self {
            Self::Whisper => "Whisper to users",
            Self::Shout => "Shout to a channel",
            Self::Selected => "Whisper or shout to the selection",
            Self::Listen => "Listen to a channel",
            Self::Join => "Join a channel",
        }
        .into()
    }

    fn value(&self) -> &Self {
        self
    }
}

/// A channel to choose.
#[derive(Clone)]
struct Place {
    choice: ChannelChoice,
    name: SharedString,
    depth: usize,
}

impl SearchableListItem for Place {
    type Value = ChannelChoice;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div().pl(indent(self.depth)).child(self.name.clone())
    }

    fn value(&self) -> &ChannelChoice {
        &self.choice
    }
}

/// The channels to choose from: those named by where the user is, those of the server `server`, and `present`, which can
/// be one of another server.
fn places(roster: &Roster, server: Option<&str>, present: Option<&ChannelChoice>) -> Vec<Place> {
    let relative = [(ChannelChoice::Mine, "Your channel"), (ChannelChoice::AboveMine, "The channel above yours"), (ChannelChoice::Root, "The root channel")];
    let mut places: Vec<Place> = relative.into_iter().map(|(choice, name)| Place { choice, name: name.into(), depth: 0 }).collect();
    if let Some(server) = server {
        let nothing = Default::default();
        let rows = roster.visible_rows(RowFilters { hidden: &nothing, collapsed: &nothing, pinned: &nothing });
        places.extend(rows.into_iter().filter_map(|row| match row.kind {
            RowKind::Channel(id) => {
                let name = roster.channel_display_name(id)?.to_string();
                Some(Place { choice: ChannelChoice::Saved { server: server.to_string(), id, name: name.clone() }, name: name.into(), depth: row.depth })
            }
            RowKind::User(_) | RowKind::Listener { .. } => None,
        }));
    }
    if let Some(choice @ ChannelChoice::Saved { server: saved_on, name, .. }) = present {
        if !places.iter().any(|place| is_same_channel(&place.choice, choice)) {
            places.push(Place { choice: choice.clone(), name: format!("{name} on {saved_on}").into(), depth: 0 });
        }
    }
    places
}

/// Whether both are one channel, which may have got another name in between.
fn is_same_channel(one: &ChannelChoice, other: &ChannelChoice) -> bool {
    match (one, other) {
        (ChannelChoice::Saved { server: one_server, id: one_id, .. }, ChannelChoice::Saved { server, id, .. }) => (one_server, one_id) == (server, id),
        _ => one == other,
    }
}

/// The users to choose from, by name: friends, the connected ones whom rumble can recognise, and those `chosen` before.
fn candidates(roster: &Roster, friends: impl Iterator<Item = SavedUser>, chosen: &[SavedUser]) -> Vec<(SavedUser, bool)> {
    let connected = roster.users.values().filter(|user| roster.my_session != Some(user.session));
    let connected = connected.filter_map(|user| Some(SavedUser { cert_hash: user.cert_hash.clone()?, name: user.name.clone() }));
    // The later ones replace the earlier ones: the present name is the best known.
    let known: BTreeMap<String, String> = chosen.iter().cloned().chain(friends).chain(connected).map(|user| (user.cert_hash, user.name)).collect();
    let is_chosen = |cert_hash: &str| chosen.iter().any(|user| user.cert_hash == cert_hash);
    let mut users: Vec<_> = known.into_iter().map(|(cert_hash, name)| (is_chosen(&cert_hash), SavedUser { cert_hash, name })).map(|(on, user)| (user, on)).collect();
    users.sort_by_cached_key(|(user, _)| user.name.to_lowercase());
    users
}

struct TargetKeyDialog {
    id: Option<DialogId>,
    /// The place of the key being edited.
    index: Option<usize>,
    kind: Entity<SelectState<SearchableVec<Kind>>>,
    users: Vec<(SavedUser, bool)>,
    channel: Entity<SelectState<SearchableVec<Place>>>,
    linked: bool,
    below: bool,
    group: Entity<InputState>,
    combo: KeyCombo,
    capture: Entity<KeystrokeCapture>,
    _subscriptions: Vec<Subscription>,
}

impl TargetKeyDialog {
    fn new(start: Start, roster: Entity<RosterView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = cx.global::<SettingsStore>().settings();
        let (index, key) = match start {
            Start::New => (None, None),
            Start::Edit(index) => (Some(index), settings.target_keys.get(index).cloned()),
            Start::WhisperTo(user) => (None, Some(TargetKey { combo: KeyCombo::default(), action: TargetAction::Speak(SpeechTarget::Users(vec![user])) })),
            Start::ShoutTo(channel) => {
                let target = ShoutTarget { linked: false, below: false, group: None, channel };
                (None, Some(TargetKey { combo: KeyCombo::default(), action: TargetAction::Speak(SpeechTarget::Channel(target)) }))
            }
        };
        let combo = key.as_ref().map(|key| key.combo.clone()).unwrap_or_default();
        let kind = key.as_ref().map_or(Kind::Whisper, |key| Kind::of(&key.action));
        let (mut chosen, mut shout) = (Vec::new(), None);
        match key.map(|key| key.action) {
            Some(TargetAction::Speak(SpeechTarget::Users(users))) => chosen = users,
            Some(TargetAction::Speak(SpeechTarget::Channel(target))) => shout = Some(target),
            Some(TargetAction::Listen(channel) | TargetAction::Join(channel)) => shout = Some(ShoutTarget { linked: false, below: false, group: None, channel }),
            Some(TargetAction::Speak(SpeechTarget::Selected)) | None => {}
        }

        let friends = settings.local_user_prefs.iter().filter_map(|(cert_hash, prefs)| Some(SavedUser { cert_hash: cert_hash.clone(), name: prefs.friend_name.clone()? }));
        let users = candidates(roster.read(cx).roster(), friends, &chosen);
        let server = connection_status::connected_server_key(cx);
        let present = shout.as_ref().map(|target| &target.channel);
        let places = places(roster.read(cx).roster(), server.as_deref(), present);
        let at = present.and_then(|present| places.iter().position(|place| is_same_channel(&place.choice, present))).map(|row| IndexPath::default().row(row));
        let channel = cx.new(|cx| SelectState::new(SearchableVec::new(places), at, window, cx).searchable(true));
        let at = Kind::ALL.iter().position(|other| *other == kind).map(|row| IndexPath::default().row(row));
        let kind = cx.new(|cx| SelectState::new(SearchableVec::new(Kind::ALL.to_vec()), at, window, cx));
        let group = shout.as_ref().and_then(|target| target.group.clone()).unwrap_or_default();
        let group = cx.new(|cx| InputState::new(window, cx).placeholder("Everyone").default_value(group));
        let dialog = cx.entity().downgrade();
        let on_key = move |combo: KeyCombo, _: &mut Window, cx: &mut App| {
            // Gone if the dialog was closed meanwhile.
            let _ = dialog.update(cx, |dialog, cx| {
                dialog.combo = combo;
                cx.notify();
            });
        };
        let capture = cx.new(|cx| KeystrokeCapture::new(combo.clone(), on_key, window, cx));
        let subscriptions = vec![
            cx.subscribe(&kind, |_, _, _: &SelectEvent<SearchableVec<Kind>>, cx| cx.notify()),
            cx.subscribe(&channel, |_, _, _: &SelectEvent<SearchableVec<Place>>, cx| cx.notify()),
            cx.subscribe(&group, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        Self {
            id: None,
            index,
            kind,
            users,
            channel,
            linked: shout.as_ref().is_some_and(|target| target.linked),
            below: shout.as_ref().is_some_and(|target| target.below),
            group,
            combo,
            capture,
            _subscriptions: subscriptions,
        }
    }

    fn kind(&self, cx: &App) -> Kind {
        self.kind.read(cx).selected_value().copied().unwrap_or(Kind::Whisper)
    }

    /// What the fields say, or what is missing.
    fn action(&self, cx: &App) -> Result<TargetAction, &'static str> {
        let channel = || self.channel.read(cx).selected_value().cloned().ok_or("Choose a channel.");
        let elsewhere = || channel().and_then(|channel| if channel == ChannelChoice::Mine { Err("You are always in your channel.") } else { Ok(channel) });
        match self.kind(cx) {
            Kind::Selected => Ok(TargetAction::Speak(SpeechTarget::Selected)),
            Kind::Whisper => {
                let users: Vec<SavedUser> = self.users.iter().filter(|(_, chosen)| *chosen).map(|(user, _)| user.clone()).collect();
                if users.is_empty() { Err("Choose at least one user.") } else { Ok(TargetAction::Speak(SpeechTarget::Users(users))) }
            }
            Kind::Shout => {
                let group = self.group.read(cx).value().trim().to_string();
                let target = ShoutTarget { linked: self.linked, below: self.below, group: (!group.is_empty()).then_some(group), channel: channel()? };
                Ok(TargetAction::Speak(SpeechTarget::Channel(target)))
            }
            Kind::Listen => elsewhere().map(TargetAction::Listen),
            Kind::Join => elsewhere().map(TargetAction::Join),
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(action) = self.action(cx) else { return };
        let key = TargetKey { combo: self.combo.clone(), action };
        cx.global_mut::<SettingsStore>().save_target_key(self.index, key);
        self.close(window, cx);
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn user_list(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.users.is_empty() {
            return hint("Nobody to choose. Your friends and the connected users who have a certificate appear here.", cx).into_any_element();
        }
        v_flex()
            .id("users")
            .max_h(px(USERS_HEIGHT))
            .overflow_y_scroll()
            .gap_1()
            .children(self.users.iter().enumerate().map(|(row, (user, chosen))| {
                Checkbox::new(("user", row)).label(user.name.clone()).checked(*chosen).on_click(cx.listener(move |dialog, checked: &bool, _, cx| {
                    if let Some((_, chosen)) = dialog.users.get_mut(row) {
                        *chosen = *checked;
                    }
                    cx.notify();
                }))
            }))
            .into_any_element()
    }

    fn shout_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_4()
                    .child(Checkbox::new("linked").label("Linked channels too").checked(self.linked).on_click(cx.listener(|dialog, checked: &bool, _, cx| {
                        dialog.linked = *checked;
                        cx.notify();
                    })))
                    .child(Checkbox::new("below").label("Sub-channels too").checked(self.below).on_click(cx.listener(|dialog, checked: &bool, _, cx| {
                        dialog.below = *checked;
                        cx.notify();
                    }))),
            )
            .child(field("Only members of the group", Input::new(&self.group).aria_label("Only members of the group")))
    }
}

impl Render for TargetKeyDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.kind(cx);
        let store = cx.global::<SettingsStore>();
        let owner = store.key_owner(&self.combo).filter(|owner| self.index.map(KeyOwner::Target) != Some(*owner));
        let taken = owner.map(|owner| format!("{} is now the key for \"{}\", which will have none.", format_combo(&self.combo), store.key_owner_label(owner)));
        let missing = self.action(cx).err().or_else(|| self.combo.key.is_empty().then_some("Record a key."));
        v_flex()
            .gap_3()
            .child(field("Action", Select::new(&self.kind).accessibility_label("Action")).child(hint(kind.hint(), cx)))
            .when(kind == Kind::Whisper, |el| el.child(field("Users", self.user_list(cx))))
            .when(matches!(kind, Kind::Shout | Kind::Listen | Kind::Join), |el| {
                let select = Select::new(&self.channel).accessibility_label("Channel").placeholder("Choose a channel").search_placeholder("Search channels");
                el.child(field("Channel", select))
            })
            .when(kind == Kind::Shout, |el| el.child(self.shout_options(cx)))
            .child(
                field("Key", self.capture.clone())
                    .children(taken.map(|text| div().text_sm().text_color(colors::status_text(cx.theme().warning, cx)).child(text))),
            )
            .child(
                h_flex()
                    .justify_end()
                    .items_center()
                    .gap_2()
                    .children(missing.map(|missing| div().flex_1().min_w_0().child(hint(missing, cx))))
                    .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|dialog, _, window, cx| dialog.close(window, cx))))
                    .child(
                        Button::new("save")
                            .primary()
                            .label(if self.index.is_some() { "Save" } else { "Add" })
                            .disabled(missing.is_some())
                            .on_click(cx.listener(|dialog, _, window, cx| dialog.save(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;

    fn roster() -> Roster {
        let mut roster = Roster { my_session: Some(1), ..Default::default() };
        for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Lobby")] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() });
        }
        for (session, name, hash) in [(1, "me", Some("m")), (2, "Anna", Some("a")), (3, "guest", None)] {
            let state = UserState { session: Some(session), name: Some(name.into()), channel_id: Some(0), hash: hash.map(Into::into), ..Default::default() };
            roster.apply_user_state(&state);
        }
        roster
    }

    fn user(cert_hash: &str, name: &str) -> SavedUser {
        SavedUser { cert_hash: cert_hash.into(), name: name.into() }
    }

    #[test]
    fn users_whom_rumble_can_recognise_are_offered_once_with_their_present_name() {
        let friends = [user("a", "Annie"), user("z", "Zoe")];
        let offered = candidates(&roster(), friends.into_iter(), &[user("a", "Ann"), user("q", "Quentin")]);
        assert_eq!(offered, [(user("a", "Anna"), true), (user("q", "Quentin"), true), (user("z", "Zoe"), false)]);
    }

    #[test]
    fn a_saved_channel_stays_offered_on_any_server() {
        let lobby = |server: &str, name: &str| ChannelChoice::Saved { server: server.into(), id: 1, name: name.into() };
        let names = |places: Vec<Place>| places.into_iter().skip(3).map(|place| place.name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(places(&roster(), Some("here:1"), None)), ["Root", "Lobby"]);
        assert_eq!(names(places(&roster(), Some("here:1"), Some(&lobby("away:1", "Lobby")))), ["Root", "Lobby", "Lobby on away:1"]);
        let renamed = places(&roster(), Some("here:1"), Some(&lobby("here:1", "Old name")));
        assert!(renamed.iter().any(|place| is_same_channel(&place.choice, &lobby("here:1", "Old name")) && place.choice == lobby("here:1", "Lobby")));
        assert_eq!(names(renamed), ["Root", "Lobby"]);
        assert_eq!(names(places(&Roster::default(), None, Some(&lobby("away:1", "Lobby")))), ["Lobby on away:1"]);
    }
}
