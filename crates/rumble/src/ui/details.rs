//! The panel at the right of the chat: who a user is, or what a channel is for.
//!
//! It opens from the roster (the menu entries "Information" and "Description", or a row's icon), follows the selected
//! row while it is open, and closes only when the user closes it.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{div, img, prelude::*, px, AnyElement, App, Context, Entity, FontWeight, ScrollHandle, SharedString, Subscription, Task, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::spinner::Spinner;
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable};

use crate::net::{NetworkBridge, PacketCount, Packets, Ping, StatsScope, UserStats};
use crate::state::{Avatar, Blob, Channel, RowKind, User};
use crate::ui::chat::DocumentView;
use crate::ui::roster::ShowDetails;
use crate::ui::roster_menu;
use crate::ui::RosterView;

/// How often the statistics on screen are asked for again, as in the official client.
const REFRESH_INTERVAL: Duration = Duration::from_secs(6);

/// The longest side of a picture, which fits the panel at its narrowest.
const MAX_PICTURE_SIZE: f32 = 260.0;

pub struct DetailsPanel {
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    open: bool,
    subject: Subject,
    /// The comment or description on screen, and the text it was made from.
    text: Option<(Arc<str>, Entity<DocumentView>)>,
    stats: Option<UserStats>,
    /// Runs while statistics are asked for.
    refresh: Option<Task<()>>,
    /// Whether "Connection statistics" is unfolded.
    counters_open: bool,
    scroll: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Subject {
    #[default]
    Nothing,
    User { session: u32, name: String },
    Channel { id: u32, name: String },
    /// What was on screen is gone from the server.
    Gone { name: String },
}

impl Subject {
    fn row(&self) -> Option<RowKind> {
        match self {
            Self::User { session, .. } => Some(RowKind::User(*session)),
            Self::Channel { id, .. } => Some(RowKind::Channel(*id)),
            Self::Nothing | Self::Gone { .. } => None,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::User { name, .. } | Self::Channel { name, .. } | Self::Gone { name } => name,
            Self::Nothing => "",
        }
    }
}

impl DetailsPanel {
    pub fn new(roster: Entity<RosterView>, net: Rc<NetworkBridge>, cx: &mut Context<Self>) -> Self {
        let subscriptions = [
            cx.observe(&roster, |panel, _, cx| panel.follow_roster(cx)),
            cx.subscribe(&roster, |panel, _, _: &ShowDetails, cx| {
                panel.open = true;
                panel.follow_roster(cx);
            }),
        ];
        Self {
            roster,
            net,
            open: false,
            subject: Subject::default(),
            text: None,
            stats: None,
            refresh: None,
            counters_open: false,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.show(Subject::Nothing);
        cx.notify();
    }

    fn show(&mut self, subject: Subject) {
        self.subject = subject;
        self.text = None;
        self.stats = None;
        self.refresh = None;
        self.scroll.set_offset(gpui::Point::default());
    }

    /// Takes over the selected row and whatever changed about it, and asks the server for what is missing.
    fn follow_roster(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let view = self.roster.read(cx);
        let roster = view.roster();
        let subject = match view.selected().or(self.subject.row()) {
            Some(RowKind::User(session)) => roster.users.get(&session).map(|user| Subject::User { session, name: user.name.clone() }),
            Some(RowKind::Channel(id)) => roster.channels.get(&id).map(|channel| Subject::Channel { id, name: channel.name.clone() }),
            None => Some(self.subject.clone()),
        };
        let subject = subject.unwrap_or_else(|| Subject::Gone { name: self.subject.name().to_string() });
        if subject.row() == self.subject.row() && subject.row().is_some() {
            self.subject = subject;
        } else if subject != self.subject {
            self.show(subject);
        }
        match self.subject {
            Subject::User { session, .. } => {
                self.roster.update(cx, |view, _| view.request_user_content(session));
                self.follow_statistics(session, cx);
            }
            Subject::Channel { id, .. } => self.roster.update(cx, |view, _| view.request_channel_description(id)),
            Subject::Nothing | Subject::Gone { .. } => {}
        }
        self.follow_text(cx);
        cx.notify();
    }

    fn follow_text(&mut self, cx: &mut Context<Self>) {
        let roster = self.roster.read(cx).roster();
        let html = match self.subject {
            Subject::User { session, .. } => roster.users.get(&session).and_then(|user| user.comment.value()),
            Subject::Channel { id, .. } => roster.channels.get(&id).and_then(|channel| channel.description.value()),
            Subject::Nothing | Subject::Gone { .. } => None,
        }
        .cloned();
        if html.as_ref() != self.text.as_ref().map(|(html, _)| html) {
            self.text = html.map(|html| {
                let document = cx.new(|cx| DocumentView::new(&html, MAX_PICTURE_SIZE, cx));
                (html, document)
            });
        }
    }

    /// Asks about `session` once in full and then for its counters, as long as the server answers such questions.
    fn follow_statistics(&mut self, session: u32, cx: &mut Context<Self>) {
        let allowed = roster_menu::may_see_statistics(self.roster.read(cx).roster(), session);
        if !allowed {
            self.refresh = None;
            self.roster.update(cx, |view, _| {
                view.request_permissions(roster_menu::ROOT_CHANNEL);
                if let Some(channel_id) = view.roster().users.get(&session).map(|user| user.channel_id) {
                    view.request_permissions(channel_id);
                }
            });
            return;
        }
        if self.refresh.is_some() {
            return;
        }
        self.net.request_user_stats(session, StatsScope::Everything);
        self.refresh = Some(cx.spawn(async move |panel, cx| loop {
            cx.background_executor().timer(REFRESH_INTERVAL).await;
            if panel.update(cx, |panel, _| panel.net.request_user_stats(session, StatsScope::Counters)).is_err() {
                break;
            }
        }));
    }

    /// Takes the server's answer about `session`; one about a user no longer on screen is ignored.
    pub fn apply_stats(&mut self, session: u32, stats: UserStats, cx: &mut Context<Self>) {
        if self.subject.row() != Some(RowKind::User(session)) {
            return;
        }
        match &mut self.stats {
            Some(current) => current.update(stats),
            None => self.stats = Some(stats),
        }
        cx.notify();
    }

    fn user_content(&self, user: &User, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let prefs = self.roster.read(cx).effective_local_prefs(cx, user.session, user.cert_hash.as_deref());
        let mut content = vec![v_flex()
            .gap_2()
            .children(user.avatar.value().map(picture))
            .child(heading(&user.name))
            .children(prefs.other_name(&user.name).map(|other| div().text_color(cx.theme().muted_foreground).child(other.text().to_string())))
            .into_any_element()];
        content.extend(self.text_content(&user.comment, cx));
        let mut facts = vec![("Registered", if user.user_id.is_some() { "Yes" } else { "No" }.to_string())];
        if let Some(stats) = &self.stats {
            facts.extend(connection_facts(stats));
        }
        content.push(fact_list(facts, cx));
        if let Some(stats) = &self.stats {
            content.push(self.counters(stats, cx));
        }
        content
    }

    fn channel_content(&self, channel: &Channel, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut content = vec![heading(&channel.name)];
        if channel.is_locked() {
            content.push(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::empty().path("icons/rumble/lock.svg"))
                    .child("You can't enter this channel")
                    .into_any_element(),
            );
        }
        content.push(self.text_content(&channel.description, cx).unwrap_or_else(|| note("No description", cx)));
        content
    }

    /// The comment or description: its text, or a spinner until it arrives. `None` when there is none.
    fn text_content(&self, blob: &Blob<Arc<str>>, cx: &App) -> Option<AnyElement> {
        if !blob.exists() {
            return None;
        }
        Some(match &self.text {
            Some((_, document)) => document.clone().into_any_element(),
            None => h_flex().gap_1p5().items_center().child(Spinner::new().small()).child(note("Loading…", cx)).into_any_element(),
        })
    }

    fn counters(&self, stats: &UserStats, cx: &mut Context<Self>) -> AnyElement {
        let open = self.counters_open;
        let chevron = if open { IconName::ChevronDown } else { IconName::ChevronRight };
        v_flex()
            .gap_2()
            .child(
                h_flex().child(
                    Button::new("details-counters")
                        .ghost()
                        .small()
                        .icon(chevron)
                        .label("Connection statistics")
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.counters_open = !panel.counters_open;
                            cx.notify();
                        })),
                ),
            )
            .when(open, |this| {
                this.child(fact_list(ping_facts(stats), cx))
                    .children(stats.total.map(|packets| packet_list("Voice packets, whole connection".into(), packets, cx)))
                    .children(stats.recent.map(|recent| {
                        packet_list(format!("Voice packets, last {}", duration_text(recent.window)).into(), recent.packets, cx)
                    }))
            })
            .into_any_element()
    }
}

impl Render for DetailsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let roster = self.roster.clone();
        let (title, content) = match &self.subject {
            Subject::User { session, .. } => {
                let user = roster.read(cx).roster().users.get(session).cloned();
                ("Information", user.map(|user| self.user_content(&user, cx)).unwrap_or_default())
            }
            Subject::Channel { id, .. } => {
                let channel = roster.read(cx).roster().channels.get(id).cloned();
                ("Channel", channel.map(|channel| self.channel_content(&channel, cx)).unwrap_or_default())
            }
            Subject::Gone { name } => {
                let connected = roster.read(cx).roster().my_session.is_some();
                let reason = if connected { "No longer on the server" } else { "Not connected" };
                ("Information", vec![heading(name), note(reason, cx)])
            }
            Subject::Nothing => ("Information", vec![note("Select a user or a channel", cx)]),
        };
        v_flex()
            .id("details-panel")
            .debug_selector(|| "details-panel".to_string())
            .role(gpui::Role::Complementary)
            .aria_label(title)
            .size_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(
                        Button::new("details-close")
                            .debug_selector(|| "details-close".to_string())
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip("Close")
                            .accessibility_label("Close")
                            .on_click(cx.listener(|panel, _, _, cx| panel.close(cx))),
                    ),
            )
            .child(
                div()
                    .id("details-content")
                    .flex_1()
                    .min_h_0()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(v_flex().p_3().gap_4().children(content)),
            )
    }
}

fn picture(avatar: &Avatar) -> AnyElement {
    let (width, height) = (avatar.width().max(1) as f32, avatar.height().max(1) as f32);
    let scale = (MAX_PICTURE_SIZE / width.max(height)).min(1.0);
    img(avatar.image().clone()).w(px(width * scale)).h(px(height * scale)).rounded_md().into_any_element()
}

fn heading(name: &str) -> AnyElement {
    div().text_lg().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(name.to_string())).into_any_element()
}

fn note(text: &'static str, cx: &App) -> AnyElement {
    div().text_color(cx.theme().muted_foreground).child(text).into_any_element()
}

fn fact_list(facts: Vec<(&'static str, String)>, cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .text_sm()
        .children(facts.into_iter().map(|(label, value)| {
            h_flex()
                .gap_2()
                .items_start()
                .child(div().w(px(100.0)).flex_shrink_0().text_color(cx.theme().muted_foreground).child(label))
                .child(div().flex_1().min_w_0().child(value))
        }))
        .into_any_element()
}

fn packet_list(title: SharedString, packets: Packets, cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
        .child(fact_list(vec![("From the user", packet_text(packets.from_client)), ("To the user", packet_text(packets.to_client))], cx))
        .into_any_element()
}

/// What the server said about who is connected and how; what it left out is left out here too.
fn connection_facts(stats: &UserStats) -> Vec<(&'static str, String)> {
    let mut facts = Vec::new();
    let mut add = |label, value: Option<String>| facts.extend(value.map(|value| (label, value)));
    add("Online", stats.online.map(duration_text));
    add("Idle", stats.idle.map(duration_text));
    add("Bandwidth", stats.bandwidth.map(|bits| format!("{:.1} kbit/s", bits as f32 / 1000.0)));
    let Some(client) = &stats.client else { return facts };
    add("Version", client.version.clone());
    add("System", client.system.clone());
    add("Address", client.address.map(|address| address.to_string()));
    if let Some(certificate) = &client.certificate {
        add("Certificate", certificate.common_name.clone());
        add("Email", certificate.email.clone());
        add("Issuer", certificate.issuer.clone());
        add("Verified", Some(if client.certificate_verified { "Yes, by the server" } else { "No" }.to_string()));
        add("Valid until", certificate.valid_until.map(|date| date.format("%Y-%m-%d").to_string()));
        add("Fingerprint", Some(certificate.fingerprint_prefix.clone()));
    }
    facts
}

fn ping_facts(stats: &UserStats) -> Vec<(&'static str, String)> {
    vec![
        ("UDP ping", ping_text(stats.udp)),
        ("UDP packets", stats.udp.packets.to_string()),
        ("TCP ping", ping_text(stats.tcp)),
        ("TCP packets", stats.tcp.packets.to_string()),
    ]
}

fn ping_text(ping: Ping) -> String {
    match ping.time {
        Some((average, deviation)) => format!("{average:.1} ms (deviation {deviation:.1} ms)"),
        None => "Not measured".to_string(),
    }
}

fn packet_text(count: PacketCount) -> String {
    match count.late_and_lost_percent() {
        Some((late, lost)) => format!("{} (late {late:.1}%, lost {lost:.1}%)", count.good),
        None => "None".to_string(),
    }
}

/// The two largest units: "45 s", "5 min 20 s", "2 h 5 min", "3 d 4 h".
fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let units = [(seconds / 86_400, "d"), (seconds / 3_600 % 24, "h"), (seconds / 60 % 60, "min"), (seconds % 60, "s")];
    let Some(first) = units.iter().position(|(count, _)| *count > 0) else { return "0 s".to_string() };
    units[first..].iter().take(2).filter(|(count, _)| *count > 0).map(|(count, unit)| format!("{count} {unit}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;
    use crate::net::{ClientDetails, VoiceOptions};

    const ME: u32 = 1;
    const BOB: u32 = 2;

    /// "me" and Bob in the root; Bob has a short comment, the channel has none.
    fn panel(cx: &mut gpui::TestAppContext) -> (Entity<RosterView>, Entity<DetailsPanel>) {
        cx.update(|cx| {
            gpui_component::init(cx);
            // Nothing in these tests saves a setting, so the file is never created.
            cx.set_global(crate::state::SettingsStore::at(std::env::temp_dir().join("rumble-details-tests").join("settings.toml")));
            let (net, _events) = NetworkBridge::spawn(None, VoiceOptions::default(), None);
            let net = Rc::new(net);
            let roster = cx.new(|cx| RosterView::new(net.clone(), Rc::new(None), false, false, cx));
            roster.update(cx, |view, _| {
                let roster = view.roster_mut();
                roster.my_session = Some(ME);
                roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() });
                roster.apply_user_state(&UserState { session: Some(ME), name: Some("me".into()), ..Default::default() });
                roster.apply_user_state(&UserState { session: Some(BOB), name: Some("bob".into()), comment: Some("<b>hi</b>".into()), ..Default::default() });
            });
            let panel = cx.new(|cx| DetailsPanel::new(roster.clone(), net, cx));
            (roster, panel)
        })
    }

    #[gpui::test]
    fn it_opens_on_request_and_follows_the_selection(cx: &mut gpui::TestAppContext) {
        let (roster, panel) = panel(cx);
        roster.update(cx, |view, cx| {
            view.select(RowKind::User(BOB));
            cx.notify();
        });
        assert!(!panel.read_with(cx, |panel, _| panel.is_open()), "a selection alone does not open it");

        roster.update(cx, |view, cx| view.show_details(RowKind::User(BOB), cx));
        panel.read_with(cx, |panel, cx| {
            assert!(panel.is_open());
            assert_eq!(panel.subject.name(), "bob");
            assert_eq!(panel.text.as_ref().unwrap().1.read(cx).plain_text().trim(), "hi");
        });

        roster.update(cx, |view, cx| {
            view.select(RowKind::Channel(0));
            cx.notify();
        });
        panel.read_with(cx, |panel, _| {
            assert_eq!(panel.subject.row(), Some(RowKind::Channel(0)));
            assert!(panel.text.is_none());
        });
    }

    #[gpui::test]
    fn it_stays_open_when_the_user_leaves_and_a_reused_session_is_someone_else(cx: &mut gpui::TestAppContext) {
        let (roster, panel) = panel(cx);
        roster.update(cx, |view, cx| view.show_details(RowKind::User(BOB), cx));
        roster.update(cx, |view, cx| {
            view.roster_mut().apply_user_remove(BOB);
            view.forget_session(BOB);
            cx.notify();
        });
        let gone = Subject::Gone { name: "bob".into() };
        panel.read_with(cx, |panel, _| {
            assert!(panel.is_open());
            assert_eq!(panel.subject, gone);
        });
        roster.update(cx, |view, cx| {
            view.roster_mut().apply_user_state(&UserState { session: Some(BOB), name: Some("eve".into()), ..Default::default() });
            cx.notify();
        });
        panel.read_with(cx, |panel, _| assert_eq!(panel.subject, gone));
    }

    #[gpui::test]
    fn an_answer_about_someone_else_is_ignored(cx: &mut gpui::TestAppContext) {
        let (roster, panel) = panel(cx);
        roster.update(cx, |view, cx| view.show_details(RowKind::User(ME), cx));
        panel.update(cx, |panel, cx| {
            assert!(panel.refresh.is_some(), "one may always ask about oneself");
            panel.apply_stats(BOB, UserStats::default(), cx);
            assert_eq!(panel.stats, None);
            panel.apply_stats(ME, UserStats::default(), cx);
            assert!(panel.stats.is_some());
            panel.close(cx);
            assert!(!panel.is_open() && panel.refresh.is_none() && panel.stats.is_none());
        });
    }

    #[gpui::test]
    fn nothing_is_asked_about_a_user_while_the_permissions_are_unknown(cx: &mut gpui::TestAppContext) {
        let (roster, panel) = panel(cx);
        roster.update(cx, |view, cx| view.show_details(RowKind::User(BOB), cx));
        assert!(panel.read_with(cx, |panel, _| panel.refresh.is_none()));
        roster.update(cx, |view, cx| {
            view.apply_permissions(0, mumble_client::permissions::Permissions::ENTER, cx);
            cx.notify();
        });
        assert!(panel.read_with(cx, |panel, _| panel.refresh.is_some()));
    }

    #[test]
    fn what_the_server_left_out_is_not_listed() {
        assert!(connection_facts(&UserStats::default()).is_empty());
        let stats = UserStats {
            bandwidth: Some(72_000),
            client: Some(ClientDetails { system: Some("Linux".into()), ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(connection_facts(&stats), [("Bandwidth", "72.0 kbit/s".to_string()), ("System", "Linux".to_string())]);
    }

    #[test]
    fn durations_show_their_two_largest_units() {
        for (seconds, text) in [(0, "0 s"), (45, "45 s"), (320, "5 min 20 s"), (3_600, "1 h"), (7_500, "2 h 5 min"), (273_600, "3 d 4 h"), (86_405, "1 d")] {
            assert_eq!(duration_text(Duration::from_secs(seconds)), text);
        }
    }
}
