//! "Server information": what is known about the server one is connected to, and how well the connection works
//! (STEP 9.21). Asked again every few seconds while the dialog is open.

use std::rc::Rc;
use std::time::Duration;

use gpui::{div, prelude::*, px, App, Context, Entity, FontWeight, Subscription, Task, Window};
use gpui_component::{v_flex, ActiveTheme, WindowExt};

use crate::net::{ConnectionReport, FallbackReason, NetworkBridge, VoiceTransportState};
use crate::ui::connection_status::{self, Phase};
use crate::ui::facts::{bandwidth_text, fact_list, packet_text, ping_text};
use crate::ui::RosterView;

/// As often as the pings that the numbers come from.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

type Facts = Vec<(&'static str, String)>;

pub fn open_server_information(roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    let information = cx.new(|cx| ServerInformation::new(roster, net, cx));
    window.open_dialog(cx, move |dialog, _, _| dialog.title("Server information").w(px(460.0)).child(information.clone()));
}

struct ServerInformation {
    roster: Entity<RosterView>,
    /// `None` until the first answer.
    report: Option<ConnectionReport>,
    _tasks: [Task<()>; 2],
    _subscriptions: [Subscription; 2],
}

impl ServerInformation {
    fn new(roster: Entity<RosterView>, net: Rc<NetworkBridge>, cx: &mut Context<Self>) -> Self {
        let (answer, answers) = async_channel::unbounded();
        let ask = cx.spawn(async move |this, cx| loop {
            // Without a connection nobody would answer, and the question would wait for the next one.
            let asked = this.update(cx, |_, cx| {
                if connection_status::current(cx).phase == Phase::Connected {
                    net.describe_connection(answer.clone());
                }
            });
            if asked.is_err() {
                break;
            }
            cx.background_executor().timer(REFRESH_INTERVAL).await;
        });
        let listen = cx.spawn(async move |this, cx| {
            while let Ok(report) = answers.recv().await {
                let shown = this.update(cx, |this, cx| {
                    this.report = Some(report);
                    cx.notify();
                });
                if shown.is_err() {
                    break;
                }
            }
        });
        let subscriptions = [connection_status::observe(cx), cx.observe(&roster, |_, _, cx| cx.notify())];
        Self { roster, report: None, _tasks: [ask, listen], _subscriptions: subscriptions }
    }
}

impl Render for ServerInformation {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = connection_status::current(cx);
        let content = v_flex().id("server-information").max_h(px(540.0)).overflow_y_scroll().gap_4();
        let (Phase::Connected, Some(target)) = (&status.phase, &status.target) else {
            return content.child("You are not connected to a server.");
        };
        let Some(report) = &self.report else { return content.child("Waiting for the connection's data…") };
        let users = self.roster.read(cx).roster().users.len();
        let server = &target.server;
        let groups = [("Server", server_facts(&server.host, server.port, users, report)), ("Voice", voice_facts(report)), ("Security", security_facts(report))];
        content.children(groups.into_iter().filter(|(_, facts)| !facts.is_empty()).map(|(title, facts)| {
            v_flex()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(cx.theme().foreground).child(title))
                .child(fact_list(facts, cx))
        }))
    }
}

fn server_facts(host: &str, port: u16, users: usize, report: &ConnectionReport) -> Facts {
    let mut facts = vec![("Host", format!("{host} port {port}"))];
    let mut add = |label, value: Option<String>| facts.extend(value.map(|value| (label, value)));
    add("Address", report.address.map(|address| address.ip().to_canonical().to_string()).filter(|address| address != host));
    add("Users", Some(report.max_users.map_or_else(|| users.to_string(), |max| format!("{users} of {max}"))));
    add("Version", report.version.clone());
    add("System", report.system.clone());
    add("TCP ping", Some(ping_text(report.tcp)));
    facts
}

fn voice_facts(report: &ConnectionReport) -> Facts {
    let Some(transport) = report.transport else { return Vec::new() };
    let mut facts = vec![("Transport", transport_text(transport).to_string())];
    let mut add = |label, value: Option<String>| facts.extend(value.map(|value| (label, value)));
    add("UDP ping", Some(ping_text(report.udp)));
    add("Bandwidth", report.voice_bandwidth.map(|bits| format!("{} while you talk", bandwidth_text(bits))));
    add("Allowed", report.max_bandwidth.map(|bits| format!("{} for each user", bandwidth_text(bits))));
    add("Sent", Some(packet_text(report.packets.from_client)));
    add("Received", Some(packet_text(report.packets.to_client)));
    facts
}

fn security_facts(report: &ConnectionReport) -> Facts {
    let Some(encryption) = &report.encryption else { return Vec::new() };
    let mut facts = vec![("Protocol", encryption.protocol.clone()), ("Cipher", encryption.cipher.clone())];
    // OCB2 with AES-128 is the only one the protocol has for voice.
    if matches!(report.transport, Some(VoiceTransportState::Udp { .. })) {
        facts.push(("Voice cipher", "AES-128, OCB2".to_string()));
    }
    let Some(certificate) = &encryption.certificate else { return facts };
    let mut add = |label, value: Option<String>| facts.extend(value.map(|value| (label, value)));
    add("Certificate", certificate.common_name.clone());
    add("Issuer", certificate.issuer.clone());
    add("Valid until", certificate.valid_until.map(|date| date.format("%Y-%m-%d").to_string()));
    add("Fingerprint", Some(certificate.fingerprint_prefix.clone()));
    facts
}

fn transport_text(transport: VoiceTransportState) -> &'static str {
    match transport {
        VoiceTransportState::Udp { confirmed: true } => "UDP",
        VoiceTransportState::Udp { confirmed: false } => "UDP, not confirmed yet",
        VoiceTransportState::Forced => "TCP, chosen in the Network settings",
        VoiceTransportState::Fallback(FallbackReason::RememberedBroken) => "TCP, because UDP did not work last time",
        VoiceTransportState::Fallback(_) => "TCP, because UDP does not work",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_not_known_is_left_out() {
        let report = ConnectionReport::default();
        let labels = |facts: Facts| facts.into_iter().map(|(label, _)| label).collect::<Vec<_>>();
        assert_eq!(labels(server_facts("h", 1, 2, &report)), ["Host", "Users", "TCP ping"]);
        assert!(voice_facts(&report).is_empty() && security_facts(&report).is_empty());
        let report = ConnectionReport { max_users: Some(10), ..report };
        assert_eq!(server_facts("h", 1, 2, &report)[1].1, "2 of 10");
        let report = ConnectionReport { address: Some(([192, 0, 2, 7], 1).into()), ..report };
        assert_eq!(server_facts("h", 1, 2, &report)[1], ("Address", "192.0.2.7".to_string()));
        assert_eq!(labels(server_facts("192.0.2.7", 1, 2, &report)), ["Host", "Users", "TCP ping"], "it would say the same twice");
    }
}
