//! Positional audio as the user sees it (PLAN.md STEP 15): its settings page, and the mark beside one's own name while others
//! hear where one is.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{App, ClipboardItem, Context, Entity, Global, IntoElement, Render, SharedString, Window, div, prelude::*, px};
use gpui_component::button::Button;
use gpui_component::setting::{SettingField, SettingGroup, SettingItem, SettingPage};
use gpui_component::{ActiveTheme, Disableable, Icon, IconName, Sizable, h_flex, v_flex};

use super::percent_text;
use super::settings::{slider_field, update_voice_options};
use crate::audio::AudioController;
use crate::audio::demo::Demo;
use crate::audio::head::HeadProfile;
use crate::audio::position::{Game, ListeningWith, MAX_DISTANCE, PositionalAudio, PositionalOptions};
use crate::game_link::{GameLink, LinkState, Unavailable};
use crate::net::NetworkBridge;
use crate::state::SettingsStore;

const ICON: &str = "icons/rumble/gamepad-2.svg";

/// What gives the Flatpak the permission that it does not have by itself.
const FLATPAK_COMMAND: &str = "flatpak override --user --device=shm me.nico9889.rumble";

const LISTENING_WITH: [(ListeningWith, &str, &str); 2] =
    [(ListeningWith::Headphones, "headphones", "Headphones"), (ListeningWith::Loudspeakers, "loudspeakers", "Loudspeakers")];

/// The game that is linked now, and who looks for one.
struct Games {
    link: GameLink,
    state: LinkState,
}

impl Global for Games {}

fn state(cx: &App) -> &LinkState {
    cx.try_global::<Games>().map_or(&LinkState::Off, |games| &games.state)
}

/// Calls `changed` whenever another game is linked, or none.
pub(super) fn observe<T: 'static>(cx: &mut Context<T>, mut changed: impl FnMut(&mut T, &mut Context<T>) + 'static) -> gpui::Subscription {
    cx.observe_global::<Games>(move |this, cx| changed(this, cx))
}

/// Starts to look for games if the settings say so, now and whenever they change.
pub(crate) fn init(net_bridge: &Rc<NetworkBridge>, cx: &mut App) {
    match GameLink::spawn(net_bridge.positional_audio().clone()) {
        Ok((link, states)) => {
            cx.set_global(Games { link, state: LinkState::Off });
            cx.spawn(async move |cx| {
                while let Ok(state) = states.recv().await {
                    cx.update(|cx| cx.global_mut::<Games>().state = state);
                }
            })
            .detach();
        }
        Err(e) => tracing::warn!("no positional audio: {e}"),
    }
    change(net_bridge, cx, |_| {});
}

/// Applies `change` to the settings of positional audio, everywhere and at once.
fn change(net_bridge: &Rc<NetworkBridge>, cx: &mut App, change: impl FnOnce(&mut PositionalOptions)) {
    let before = options(cx);
    let mut options = before;
    change(&mut options);
    net_bridge.positional_audio().set_options(options);
    if options != before {
        cx.global_mut::<SettingsStore>().set_positional_audio(options);
    }
    // The bandwidth of the voice depends on it.
    update_voice_options(net_bridge, cx, |_| {});
    if let Some(games) = cx.try_global::<Games>() {
        games.link.set_enabled(options.enabled);
    }
}

fn options(cx: &App) -> PositionalOptions {
    cx.global::<SettingsStore>().settings().positional_audio
}

/// What the mark beside one's own name says.
pub(super) struct Mark {
    pub(super) icon: &'static str,
    pub(super) tooltip: SharedString,
    pub(super) spoken: &'static str,
}

/// The mark while the server gets one's position.
pub(super) fn mark(cx: &App) -> Option<Mark> {
    let LinkState::Linked(game) = state(cx) else { return None };
    if game.context.is_empty() {
        return None;
    }
    let tooltip = format!("Connected to {}. Players in the same game hear you from where you are.", shown_name(game));
    Some(Mark { icon: ICON, tooltip: tooltip.into(), spoken: "position in the game sent" })
}

/// A game can write anything as its name.
fn shown_name(game: &Game) -> String {
    const LONGEST: usize = 40;
    let name: String = game.name.chars().filter(|character| !character.is_control()).collect();
    match name.trim() {
        "" => "a game".into(),
        long if long.chars().count() > LONGEST => long.chars().take(LONGEST).chain(['…']).collect(),
        name => name.into(),
    }
}

/// What the page says about the state, and what else there is to know about it.
fn status_text(state: &LinkState) -> (SharedString, Option<SharedString>) {
    match state {
        LinkState::Off => ("Off".into(), None),
        LinkState::Unavailable(Unavailable::FlatpakPermission) => ("No access to games".into(), None),
        LinkState::Unavailable(Unavailable::System(reason)) => ("No access to games".into(), Some(reason.clone().into())),
        LinkState::Searching => ("No game found".into(), Some("The game has to support Mumble, by itself or with a mod.".into())),
        LinkState::Linked(game) => {
            let who = "The game does not say who plays with you, so your position is not sent.";
            (format!("Connected to {}", shown_name(game)).into(), game.context.is_empty().then(|| who.into()))
        }
    }
}

pub(super) fn page(net_bridge: &Rc<NetworkBridge>, try_it: &Entity<TryIt>, cx: &App) -> SettingPage {
    let state = state(cx);
    let changing = |change_options: fn(&mut PositionalOptions, SharedString)| {
        let net_bridge = net_bridge.clone();
        move |value: SharedString, cx: &mut App| change(&net_bridge, cx, |options| change_options(options, value))
    };

    let mut game = SettingGroup::new().title("Game");
    if *state == LinkState::Unavailable(Unavailable::FlatpakPermission) {
        game = game.item(SettingItem::render(|_, _, cx| permission_reminder(cx)));
    }
    let switch = SettingField::switch(|cx: &App| options(cx).enabled, {
        let net_bridge = net_bridge.clone();
        move |enabled: bool, cx: &mut App| change(&net_bridge, cx, |options| options.enabled = enabled)
    });
    game = game.item(
        SettingItem::new("Positional audio", switch)
            .description("Players in the same game hear you from where you are. The server also gets your position, the game and your name in it."),
    );
    if options(cx).enabled {
        let (status, detail) = status_text(state);
        let shown = SettingField::render(move |_, _, cx| div().text_sm().text_color(cx.theme().muted_foreground).child(status.clone()));
        let item = SettingItem::new("Status", shown);
        game = game.item(match detail {
            Some(detail) => item.description(detail),
            None => item,
        });
    }

    let listening_with = SettingField::dropdown(
        LISTENING_WITH.map(|(_, key, label)| (key.into(), label.into())).to_vec(),
        |cx: &App| LISTENING_WITH.iter().find(|(with, ..)| *with == options(cx).listening_with).map_or("", |(_, key, _)| key).into(),
        changing(|options, key| {
            if let Some((with, ..)) = LISTENING_WITH.iter().find(|(_, listed, _)| key == *listed) {
                options.listening_with = *with;
            }
        }),
    );
    let sound_profile = {
        let (try_it, choose) = (try_it.clone(), changing(|options, name| {
            if let Some(profile) = HeadProfile::ALL.into_iter().find(|profile| profile_name(*profile) == name) {
                options.profile = profile;
            }
        }));
        let profiles = HeadProfile::ALL.map(|profile| (profile_name(profile), profile_name(profile))).to_vec();
        [
            SettingItem::new("Sound profile", SettingField::dropdown(profiles, |cx: &App| profile_name(options(cx).profile), choose))
                .disabled(options(cx).listening_with != ListeningWith::Headphones)
                .description("For headphones. Choose the one where each voice comes from the place it names."),
            SettingItem::render(move |_, _, _| try_it.clone()),
        ]
    };
    let listening = SettingGroup::new().title("Listening").item(SettingItem::new("Listening with", listening_with)).items(sound_profile);

    SettingPage::new("Positional audio").icon(Icon::empty().path(ICON)).group(game).group(listening).group(distances(net_bridge))
}

fn profile_name(profile: HeadProfile) -> SharedString {
    format!("Profile {}", profile as usize + 1).into()
}

fn distances(net_bridge: &Rc<NetworkBridge>) -> SettingGroup {
    let slider = |name, range, step, text: fn(f32) -> String, value: fn(&PositionalOptions) -> f32, set: fn(&mut PositionalOptions, f32)| {
        let (moving, stopped) = (net_bridge.positional_audio().clone(), net_bridge.clone());
        let apply = move |value: f32, cx: &mut App| {
            let mut options = options(cx);
            set(&mut options, value);
            PositionalAudio::set_options(&moving, options);
        };
        slider_field(name, range, step, text, move |cx| value(&options(cx)), apply, move |value, cx| change(&stopped, cx, |options| set(options, value)))
    };
    let meters = |value: f32| format!("{value} m");
    SettingGroup::new()
        .title("Distance")
        .item(SettingItem::new(
            "Full volume up to",
            slider("Full volume up to", 0.0..=20.0, 0.5, meters, |options| options.full_volume_up_to, |options, value| options.full_volume_up_to = value),
        ))
        .item(SettingItem::new(
            "Quietest from",
            slider("Quietest from", 1.0..=MAX_DISTANCE, 1.0, meters, |options| options.quietest_from, |options, value| options.quietest_from = value),
        ))
        .item(
            SettingItem::new(
                "Volume of distant voices",
                slider(
                    "Volume of distant voices",
                    0.0..=100.0,
                    5.0,
                    |value| percent_text(value / 100.0),
                    |options| options.distant_volume * 100.0,
                    |options, value| options.distant_volume = value / 100.0,
                ),
            )
            .description("At 0%, they are silent."),
        )
}

/// What to do when the Flatpak has no access to games.
fn permission_reminder(cx: &App) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .gap_2()
        .items_start()
        .text_sm()
        .child(Icon::new(IconName::TriangleAlert).flex_none().mt(px(4.)).text_color(crate::ui::colors::status_icon(cx.theme().warning, cx)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child("Games cannot be found without access to shared memory.")
                .child(div().text_color(muted).child("It is shared by all your programs, not only games. Run this command, then restart Rumble."))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().font_family(cx.theme().mono_font_family.clone()).child(FLATPAK_COMMAND))
                        .child(
                            Button::new("copy-flatpak-command")
                                .small()
                                .icon(IconName::Copy)
                                .label("Copy")
                                .on_click(|_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(FLATPAK_COMMAND.into()))),
                        ),
                ),
        )
}

/// The button that plays the voice which says where it is. It stops with the window.
pub(super) struct TryIt {
    net_bridge: Rc<NetworkBridge>,
    audio: Option<Rc<RefCell<AudioController>>>,
    demo: Option<Demo>,
    problem: Option<SharedString>,
}

impl TryIt {
    pub(super) fn new(net_bridge: Rc<NetworkBridge>, audio: Option<Rc<RefCell<AudioController>>>) -> Self {
        Self { net_bridge, audio, demo: None, problem: None }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if self.demo.take().is_some() {
            return;
        }
        let Some(audio) = &self.audio else { return };
        let started = audio.borrow().output_device().map_err(|e| e.to_string()).and_then(|device| {
            let settings = self.net_bridge.positional_audio().clone();
            Demo::start(device, settings, self.net_bridge.output_volume().clone()).map_err(|e| e.to_string())
        });
        match started {
            Ok(demo) => (self.demo, self.problem) = (Some(demo), None),
            Err(e) => self.problem = Some(format!("Unable to play the voice: {e}").into()),
        }
    }
}

impl Render for TryIt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, label) = if self.demo.is_some() { ("icons/rumble/circle-stop.svg", "Stop") } else { ("icons/rumble/headphones.svg", "Try it") };
        h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .justify_end()
            .children(self.problem.clone().map(|problem| div().flex_1().min_w_0().text_sm().text_color(crate::ui::colors::status_text(cx.theme().danger, cx)).child(problem)))
            .child(
                Button::new("try-positional-audio")
                    .small()
                    .icon(Icon::empty().path(icon))
                    .label(label)
                    .disabled(self.audio.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn game(name: &str, context: &[u8]) -> LinkState {
        LinkState::Linked(Arc::new(Game { name: name.into(), context: context.to_vec(), identity: String::new() }))
    }

    #[test]
    fn the_status_says_what_is_going_on() {
        let text = |state: LinkState| status_text(&state).0.to_string();
        assert_eq!(text(LinkState::Searching), "No game found");
        assert_eq!(text(game("Minetest", b"x")), "Connected to Minetest");
        assert_eq!(text(game("\n \u{7}", b"x")), "Connected to a game");
        assert_eq!(text(game(&"a".repeat(256), b"x")), format!("Connected to {}…", "a".repeat(40)));
        assert!(status_text(&game("Minetest", b"")).1.is_some_and(|detail| detail.contains("not sent")));
    }

    #[gpui::test]
    fn the_mark_is_there_while_the_position_is_sent(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert!(mark(cx).is_none());
            let (link, _states) = GameLink::spawn(PositionalAudio::default()).unwrap();
            cx.set_global(Games { link, state: game("Minetest", b"x") });
            assert!(mark(cx).unwrap().tooltip.contains("Minetest"));
            cx.global_mut::<Games>().state = game("Minetest", b"");
            assert!(mark(cx).is_none());
        });
    }
}
