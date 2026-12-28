//! Talking UI (PLAN.md STEP 7): a minimal top-level window mirroring which users in the local user's
//! *current* channel are actively talking right now — the plan's permanent replacement for the
//! in-game overlay (`libmumble`'s plugin-based overlay hooking is out of scope for this project, see
//! PLAN.md's "Vincoli di progetto"). Toggled from the main window's menu
//! ([`crate::main`]'s `ToggleTalkingUi` action); on/off state is persisted (`state::SettingsStore`),
//! everything else about it (position, size) resets every run — the original client only persists the
//! window's on-screen *position*, not shown here (see the "Known gap" note below).
//!
//! **Content, decided with the user (2026-07-26) rather than guessed from PLAN.md's terse "canale
//! corrente + stato chi parla" wording**: matches the original's own decluttering intent
//! (`TalkingUI::on_talkingStateChanged`, `mumble/src/mumble/TalkingUI.cpp`) — a user appears in the
//! list *only* while actually transmitting voice (`User::talking`, STEP 6b), not for the whole time
//! they're merely present in the channel. This is deliberately simpler than the original in one way:
//! no local-user-always-visible option (`Settings::bTalkingUI_LocalUserStaysVisible`) — that's a
//! second persisted setting the user didn't ask for here, not implemented.
//!
//! **Window kind — revised after the user rejected the first pick as not actually staying on top**.
//! The first version used [`gpui::WindowKind::PopUp`] on the strength of source-verified real
//! always-on-top on macOS (`NSPopUpWindowLevel`) and Windows (`WS_EX_TOPMOST`) — but on Wayland,
//! confirmed by reading `WaylandSurfaceState::new`, `PopUp` gets **no special case at all**: it falls
//! through to "all other `WindowKind`s result in a regular xdg surface," with no parent and no
//! stacking hint whatsoever. Live on this dev environment (GNOME/Mutter) that meant the window didn't
//! even stay above `rumble`'s own main window — confirmed by the user, who rightly didn't accept "it's
//! a documented Wayland limitation" as the end of it once a same-app parent/child relationship was on
//! the table as an alternative.
//!
//! **Now uses [`gpui::WindowKind::Floating`]** instead, specifically because of what
//! `gpui_linux::linux::wayland::client::WaylandClient::open_window` does differently for it: "Popups
//! name their parent explicitly. Other kinds are parented to the focused window" — for `Floating`
//! (and `Dialog`), `WaylandSurfaceState::new` calls `toplevel.set_parent(xdg_parent)` using whichever
//! window currently holds Wayland keyboard focus, and `xdg_toplevel::set_parent` is a **core
//! `xdg_shell` request**, not a wlr-specific extension — every compositor, Mutter included, is expected
//! to keep a child toplevel stacked above its named parent. This is a materially different, better-
//! grounded claim than `PopUp`'s: not "always on top of every window on the desktop" (Wayland still has
//! no protocol for that, at all, regardless of `WindowKind` — see the module's earlier revision for why
//! that part of the ask was never achievable here), but "stays above `rumble`'s own main window" —
//! which is the concrete, testable thing the user actually asked for, and does hold live on this dev
//! environment as long as the main window is already focused when the Talking UI is (re)shown, which is
//! always true for the interactive path (toggling from the menu necessarily means the main window's
//! menu was just clicked). **One accepted trade-off, disclosed not hidden**: `gpui_windows::window`'s
//! source shows `Floating` does **not** get the `WS_EX_TOPMOST` flag `PopUp` had on Windows — a real,
//! source-only-verified regression on that one platform, accepted because it's not live-testable here
//! either way and the Linux/Wayland behavior is what's actually been demonstrated to the user.
//! **One remaining known gap**: the *startup* auto-restore call (`ui::app_menu::
//! restore_startup_visibility`, invoked once right after the main window opens) can race the
//! compositor's own keyboard-focus `enter` event for that brand-new window — `keyboard_focused_window`
//! is only set reactively when that event is dispatched (confirmed in `client.rs`), not synchronously
//! at window-creation time, so a Talking UI restored at that exact moment could in principle come up
//! unparented. Not solvable by polling/guessing a delay (this codebase's own established position,
//! see STEP 5.8's "no is-it-settled-yet heuristic" lesson) without a real activation-observer hook,
//! which `gpui` doesn't expose publicly (`Window::activation_observers` is `pub(crate)` only) — left as
//! a known, disclosed edge case rather than a fake fix; the far more common interactive toggle path
//! is unaffected.
//!
//! **Open issue, accepted as final rather than a bug to keep chasing**: the Talking UI still doesn't
//! stay above *other applications'* windows on this dev environment (GNOME/Mutter) — only above
//! `rumble`'s own main window, via the `Floating`/`set_parent` mechanism above. This was investigated
//! to the bottom, not just asserted: `wayland-info` against this exact live compositor session lists
//! every global protocol Mutter advertises, and `zwlr_layer_shell_v1` (the one Wayland extension that
//! provides real desktop-wide top-layer stacking) is **not among them** — confirmed empirically, not
//! only inferred from "GNOME doesn't implement wlr protocols" folklore. Core `xdg_shell` itself has no
//! alternative primitive for it (parent/child stacking, used above, only ever holds relative to a
//! *named parent* — there is no "stack above everything" request in the protocol at all). Falling back
//! to `gpui`'s X11 backend wouldn't help either: its `_NET_WM_STATE` atom table
//! (`gpui_linux::linux::x11::window`) has no `_NET_WM_STATE_ABOVE` entry, so even `PopUp`'s
//! override-redirect X11 path never requested the one EWMH hint that would have given genuine
//! above-all-apps behavior there. **The user independently confirmed the original Qt client has the
//! identical gap on this same Wayland session** — `Qt::WindowStaysOnTopHint` has nothing better to map
//! onto under Qt's own Wayland backend either, for the same protocol-level reason. Logged here as a
//! permanently accepted platform limitation (not `rumble`-specific, not fixable from application code
//! on this compositor), rather than re-opened every time it resurfaces.
//!
//! **Chrome — corrected after live testing found the first cut unusable**: an initial version left
//! `window_decorations` at its default (no drag strip, no close button, menu-only toggle) on the
//! reasoning that this is a passive glance overlay. Live on this dev environment (no server-side
//! decorations, same finding as STEP 5.1) that meant a window with genuinely no way to move or close it
//! except going back to the main window's menu — flagged directly by the user as the same mistake
//! `ui::image_viewer` already went through in STEP 5.8 (ship a custom-chrome window with no way to
//! reposition/dismiss it). Fixed the same way that STEP settled on: `window_decorations:
//! Some(WindowDecorations::Client)`, `gpui_component::window_border()` wrapping the content for
//! resize-by-edge-drag, a dedicated top strip whose *empty* area calls `Window::start_window_move()` on
//! mouse-down (laid out as a flex sibling of the close button, never overlapping it — the STEP 5.8
//! "whole background draggable eats button clicks" regression, avoided by construction here from the
//! start instead of rediscovered live), and a close button calling `on_close` (see [`TalkingUiWindow`]).
//! Closing via that button and closing via the menu's own `ToggleTalkingUi` toggle now converge on the
//! exact same persisted state (`SettingsStore::set_show_talking_ui(false)` either way) — see
//! `ui::app_menu`'s `on_close` construction for how the two paths share it instead of diverging.
//!
//! **Known gap, deliberately out of scope**: the original persists the window's on-screen *position*
//! across restarts (`Settings::qpTalkingUI_Position`, saved once from `MainWindow`'s close handler).
//! The user's actual ask for this STEP was only "the on/off setting must be persisted" — position always
//! resets to centered on the primary display.
//! Revisit if a future STEP wants full parity here.
//!
//! **Known gap, deliberately out of scope**: the window doesn't resize to fit its content the way the
//! original's `TalkingUI::updateUI` does — a fixed size that scrolls if many users are talking at once,
//! to avoid reopening the exact class of Wayland async-`configure`-timing bugs `ui::image_viewer` hit
//! (and fixed) in STEP 5.8 for a *different* dynamic-sizing feature.

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, size, App, Bounds, Context, Entity, IntoElement, MouseButton, ParentElement, Pixels, Render, Styled,
    Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};
use gpui_component::{avatar::Avatar, button::Button, h_flex, v_flex, window_border, ActiveTheme, Icon, IconName, Sizable, Size};

use crate::audio::levels::HeardAs;
use crate::state::{LocalUserPrefs, Roster, User};
use crate::ui::single_window::SingleWindow;
use crate::ui::RosterView;

/// Fixed content size (see module doc's "no resize-to-content" note) — tall enough for a handful of
/// simultaneous talkers before it scrolls, narrow enough to sit unobtrusively at a screen edge.
const WINDOW_SIZE: gpui::Size<gpui::Pixels> = size(px(260.), px(320.));

/// Height of the draggable top strip / close button row — same pattern and rationale as
/// `ui::image_viewer::TOP_BAR_HEIGHT` (a dedicated flex sibling, not the whole background, so
/// `Window::start_window_move()` can never swallow the close button's own click).
const TOP_BAR_HEIGHT: Pixels = px(28.);

type TalkingUiState = SingleWindow<TalkingUiWindow>;

/// Shows or hides the singleton Talking UI window — the one entry point `main.rs`'s `ToggleTalkingUi`
/// action (and startup, restoring the persisted setting) calls into. `on_close` is invoked if/when the
/// user dismisses the window from its own close button (as opposed to the menu toggle) — see
/// `ui::app_menu`'s doc for why the two need to converge on the same persisted-state update rather than
/// letting the close button silently desync the menu's checkmark.
pub fn set_visible(visible: bool, roster: Entity<RosterView>, on_close: Rc<dyn Fn(&mut App)>, cx: &mut App) {
    if visible {
        show(roster, on_close, cx);
    } else {
        hide(cx);
    }
}

/// Whether the window is there, or about to be.
pub(crate) fn is_open(cx: &mut App) -> bool {
    // Not by updating it: the caller may be doing that.
    let handle = TalkingUiState::handle(cx).map(|window| gpui::AnyWindowHandle::from(window).window_id());
    TalkingUiState::is_opening(cx) || handle.is_some_and(|id| cx.windows().iter().any(|window| window.window_id() == id))
}

fn show(roster: Entity<RosterView>, on_close: Rc<dyn Fn(&mut App)>, cx: &mut App) {
    if is_open(cx) {
        return;
    }

    let bounds = Bounds::centered(None, WINDOW_SIZE, cx);
    TalkingUiState::open(
        cx,
        WindowOptions {
            app_id: Some(crate::app_identity::identifier()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            kind: WindowKind::Floating,
            window_background: WindowBackgroundAppearance::Opaque,
            // Client-side decorations: same rationale as `RumbleWindow`'s own main window (see
            // `ui/main_window.rs`) — without this, `window_border()` below draws no resize hitboxes/shadow at all
            // on a compositor without server-side decoration support (this dev environment).
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |_window, cx| cx.new(|cx| TalkingUiWindow::new(roster, on_close, cx)),
    );
}

fn hide(cx: &mut App) {
    TalkingUiState::close(cx);
}

struct TalkingUiWindow {
    roster: Entity<RosterView>,
    /// Invoked by the close button (only — the menu's own `ToggleTalkingUi` action closes this window
    /// through `hide()` directly and never touches this) so the persisted setting and the menu's
    /// checkmark stay in sync no matter which of the two the user actually clicks.
    on_close: Rc<dyn Fn(&mut App)>,
    /// Repaints this window whenever the roster changes (any `NetEvent` fold in `event_loop.rs` that calls
    /// `cx.notify()` on the roster entity — in particular `NetEvent::TalkingChanged`) — `cx.observe`
    /// fires regardless of which window owns the observed entity, so this needs no wiring on
    /// `event_loop.rs`'s side beyond already-existing `cx.notify()` calls.
    _subscription: Subscription,
}

impl TalkingUiWindow {
    fn new(roster: Entity<RosterView>, on_close: Rc<dyn Fn(&mut App)>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&roster, |_, _, cx| cx.notify());
        Self { roster, on_close, _subscription: subscription }
    }
}

impl Render for TalkingUiWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A talker's row in the roster may be out of sight, so nothing else asks for the avatar.
        self.roster.update(cx, |view, _| {
            let roster = view.roster();
            let channel_id = roster.my_channel_id();
            let talkers: Vec<u32> = channel_id.map(|id| users_to_show(roster, id).iter().map(|user| user.session).collect()).unwrap_or_default();
            view.request_avatars(talkers);
        });
        let roster_view = self.roster.read(cx);
        let roster = roster_view.roster();

        let body = match roster.my_channel_id() {
            None => div().text_sm().text_color(cx.theme().muted_foreground).child("Not connected").into_any_element(),
            Some(channel_id) => {
                let channel_name = roster.channel_display_name(channel_id).unwrap_or("channel").to_string();
                let talkers = users_to_show(roster, channel_id);
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(channel_name))
                    .children(talkers.into_iter().map(|user| {
                        let prefs = roster_view.effective_local_prefs(cx, user.session, user.cert_hash.as_deref());
                        render_talker(user, roster.my_session == Some(user.session), &prefs, cx)
                    }))
                    .into_any_element()
            }
        };

        let content = v_flex()
            .size_full()
            .bg(cx.theme().background)
            // This window has no `Root`, which would set these.
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .child(
                // Drag area + close button as flex siblings, never overlapping — see the module doc's
                // "Chrome" section for why that geometric separation (not paint order) is load-bearing.
                h_flex()
                    .h(TOP_BAR_HEIGHT)
                    .flex_shrink_0()
                    .items_center()
                    .child(
                        div()
                            .id("talking-ui-drag-area")
                            .flex_1()
                            .h_full()
                            .on_mouse_down(MouseButton::Left, |_event, window, _cx| window.start_window_move()),
                    )
                    .child(
                        div().pr_1().child(
                            Button::new("talking-ui-close").icon(IconName::WindowClose).tooltip("Close").accessibility_label("Close Talking UI").on_click(
                                cx.listener(|this, _, window, cx| {
                                    window.remove_window();
                                    (this.on_close)(cx);
                                }),
                            ),
                        ),
                    ),
            )
            .child(div().id("talking-ui-body").flex_1().w_full().p_2().overflow_y_scroll().child(body));

        window_border().child(content)
    }
}

/// The users to show: those in `channel_id` who are *currently* talking (see the module doc's content decision), and
/// whoever whispers or shouts from another channel, sorted by name for a stable, readable order. Factored out from `Render::render`
/// so it's testable without a real window.
fn users_to_show(roster: &Roster, channel_id: u32) -> Vec<&User> {
    let mut talkers: Vec<&User> = roster.users.values().filter(|u| is_shown(u, channel_id)).collect();
    talkers.sort_by_cached_key(|u| u.name.clone());
    talkers
}

fn is_shown(user: &User, channel_id: u32) -> bool {
    match user.talking {
        Some(HeardAs::Whisper | HeardAs::Shout) => true,
        Some(HeardAs::Speech | HeardAs::Listened) => user.channel_id == channel_id,
        None => false,
    }
}

/// One talker row — avatar/icon, name, mute/deafen status icon, same building blocks
/// (`ui::user_status_icon_path`, `avatar::Avatar`) `ui::roster::render_row` uses
/// for its own user rows, minus the click/selection handling this read-only window has no use for.
/// Every user reaching this function is already known to be talking (the caller already filtered), so
/// the talking-border highlight is unconditional here, unlike `ui::roster`'s own conditional one.
fn render_talker(user: &User, is_self: bool, prefs: &LocalUserPrefs, cx: &App) -> impl IntoElement {
    let avatar = user.avatar.value().map(|avatar| avatar.image().clone());
    let status_icon = super::user_status_icon_path(user);

    h_flex()
        .gap_1p5()
        .items_center()
        .child(
            Avatar::new()
                .placeholder(Icon::new(IconName::CircleUser).text_color(cx.theme().muted_foreground))
                .when_some(avatar, |avatar, image| avatar.src(image))
                .with_size(Size::Small)
                .border_2()
                .border_color(crate::ui::colors::talking_ring(cx)),
        )
        // STEP 9.5 (F08): bold as well as ringed, so the state isn't carried by colour alone.
        .child(div().font_weight(gpui::FontWeight::BOLD).child(user.name.clone()))
        .children(user.recording.then(|| super::recording_mark(("recording", u64::from(user.session)).into(), cx)))
        .children(super::voice_icon(user.talking, is_self).map(|icon| {
            div()
                .id(("voice", u64::from(user.session)))
                .aria_label(icon.label)
                .child(Icon::empty().path(icon.path).text_color(cx.theme().foreground))
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(icon.label).build(window, cx))
        }))
        .children(prefs.other_name(&user.name).map(|other| div().text_color(cx.theme().muted_foreground).child(other.text().to_string())))
        .children(
            status_icon
                .into_iter()
                .chain(super::local_pref_icons(prefs).map(|icon| icon.path))
                .map(|path| Icon::empty().path(path).text_color(cx.theme().muted_foreground)),
        )
        .children(super::local_volume_tag(prefs, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `User` field is `pub` (see `state::roster`), so a plain struct literal is enough — no need
    /// to round-trip through a fabricated `UserState` delta just to get a test fixture.
    fn user(session: u32, channel_id: u32, name: &str, talking: bool) -> User {
        User {
            session,
            name: name.to_string(),
            channel_id,
            mute: false,
            deaf: false,
            suppress: false,
            self_mute: false,
            self_deaf: false,
            priority_speaker: false,
            recording: false,
            listening_channels: Default::default(),
            avatar: Default::default(),
            comment: Default::default(),
            talking: talking.then_some(HeardAs::Speech),
            cert_hash: None,
            user_id: None,
        }
    }

    fn roster_with(users: Vec<User>) -> Roster {
        let mut roster = Roster::default();
        for user in users {
            roster.users.insert(user.session, user);
        }
        roster
    }

    #[test]
    fn only_talking_users_in_the_given_channel_are_included() {
        let roster = roster_with(vec![
            user(1, 10, "alice", true),
            user(2, 10, "bob", false),
            user(3, 20, "carol", true),
        ]);

        let talkers = users_to_show(&roster, 10);
        assert_eq!(talkers.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(), vec!["alice"]);
    }

    #[test]
    fn whoever_whispers_or_shouts_is_shown_wherever_they_are() {
        let mut others: Vec<User> = (1..).zip(["whispers", "shouts", "is listened to"]).map(|(session, name)| user(session, 20, name, true)).collect();
        others[0].talking = Some(HeardAs::Whisper);
        others[1].talking = Some(HeardAs::Shout);
        others[2].talking = Some(HeardAs::Listened);
        assert_eq!(users_to_show(&roster_with(others), 10).iter().map(|user| user.name.as_str()).collect::<Vec<_>>(), ["shouts", "whispers"]);
    }

    #[test]
    fn talkers_are_sorted_by_name() {
        let roster = roster_with(vec![user(1, 10, "zara", true), user(2, 10, "amir", true)]);

        let talkers = users_to_show(&roster, 10);
        assert_eq!(talkers.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(), vec!["amir", "zara"]);
    }

    #[test]
    fn an_empty_channel_produces_no_talkers() {
        let roster = roster_with(vec![user(1, 10, "alice", false)]);
        assert!(users_to_show(&roster, 10).is_empty());
        assert!(users_to_show(&roster, 999).is_empty());
    }
}
