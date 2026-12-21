//! Connection status as the user sees it (UX-03, STEP 9.5, review F03): which server a connection is for,
//! and whether it is in progress, waiting for a certificate decision, up, or failed.
//!
//! `state::ConnectionState` only knows connected/disconnected/error and has no server name — the network
//! bridge's events never carry one. This status adds what the UI needs on top of the same `NetEvent`
//! stream: [`begin_connecting`] records the target when the user clicks Connect (`ui::server_list`, or
//! Trust in `ui::cert_trust`), and `main.rs`'s event loop folds every event through [`apply_event`].
//!
//! Kept as a `gpui::Global` because three windows read it (main window title and status line, Server List
//! rows and error, the compose placeholder via the roster), and none of them owns the others. Views that
//! show it call [`observe`] so they re-render when it changes. The fold itself ([`ConnectionStatus::apply`])
//! is plain data, tested without gpui.

use gpui::{App, Context, Global, Subscription};

use crate::net::NetEvent;

/// What the connection is for: the label shown to the user (a favorite's name, or `host:port`) and, when
/// it came from the Server List, the favorite's id so that window can mark the right row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectTarget {
    pub label: String,
    pub favorite_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    /// Nothing in progress, no error to show (startup, a user-initiated disconnect, a cancelled attempt).
    #[default]
    Idle,
    /// Connect was clicked; TCP/TLS/handshake still running (bounded by `net::bridge`'s 30 s timeout).
    Connecting,
    /// The attempt stopped at an untrusted certificate and `ui::cert_trust`'s window is asking the user.
    AwaitingTrust,
    Connected,
    /// The attempt failed before `ServerConnected` (wrong password, unreachable host, timeout, ...).
    ConnectFailed { reason: String },
    /// An established connection ended with a reason (kicked, server gone, ping timeout, ...).
    ConnectionLost { reason: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionStatus {
    pub phase: Phase,
    /// The last target the user connected to; kept after a failure so the error can name it.
    pub target: Option<ConnectTarget>,
}

impl Global for ConnectionStatus {}

impl ConnectionStatus {
    /// The user started a connection attempt to `target` (also a retry after trusting a certificate).
    pub fn begin(&mut self, target: ConnectTarget) {
        self.target = Some(target);
        self.phase = Phase::Connecting;
    }

    /// The user cancelled an attempt (or rejected a certificate): back to idle, no error.
    pub fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }

    /// Folds one network event. Events that say nothing about the connection itself are ignored.
    pub fn apply(&mut self, event: &NetEvent) {
        match event {
            NetEvent::ServerConnected { .. } => self.phase = Phase::Connected,
            NetEvent::ServerDisconnected { reason: None } => self.phase = Phase::Idle,
            NetEvent::ServerDisconnected { reason: Some(reason) } => {
                let reason = reason.clone();
                self.phase = match self.phase {
                    Phase::Connected => Phase::ConnectionLost { reason },
                    _ => Phase::ConnectFailed { reason },
                };
            }
            NetEvent::CertificateUntrusted { .. } => self.phase = Phase::AwaitingTrust,
            NetEvent::ChannelState(_)
            | NetEvent::ChannelRemove(_)
            | NetEvent::UserState(_)
            | NetEvent::UserRemove(_)
            | NetEvent::InitialSyncComplete
            | NetEvent::PermissionDenied(_)
            | NetEvent::PermissionsGranted { .. }
            | NetEvent::PermissionsDropped
            | NetEvent::UserStats { .. }
            | NetEvent::TextMessage(_)
            | NetEvent::ServerConfig(_)
            | NetEvent::VoiceUnavailable { .. }
            | NetEvent::VoiceTransportChanged { .. }
            | NetEvent::TalkingChanged { .. }
            | NetEvent::WelcomeText(_) => {}
        }
    }

    fn target_label(&self) -> &str {
        self.target.as_ref().map_or("the server", |t| t.label.as_str())
    }

    /// Whether the attempt for the favorite `favorite_id` is in progress (Server List row state).
    pub fn is_connecting_to(&self, favorite_id: &str) -> bool {
        self.phase == Phase::Connecting && self.target.as_ref().and_then(|t| t.favorite_id.as_deref()) == Some(favorite_id)
    }

    /// One line for the main window's title bar, or `None` when there is nothing to say (idle).
    /// `channel` is the local user's current channel, if known.
    pub fn status_line(&self, channel: Option<&str>) -> Option<String> {
        let server = self.target_label();
        match &self.phase {
            Phase::Idle => None,
            Phase::Connecting => Some(format!("Connecting to {server}…")),
            Phase::AwaitingTrust => Some(format!("Waiting for you to trust the certificate of {server}")),
            Phase::Connected => Some(match channel {
                Some(channel) => format!("{channel} on {server}"),
                None => format!("Connected to {server}"),
            }),
            Phase::ConnectFailed { .. } => Some(format!("Couldn't connect to {server}")),
            Phase::ConnectionLost { .. } => Some(format!("Disconnected from {server}")),
        }
    }

    /// The failure reason to show next to [`Self::status_line`], if the last attempt or connection failed.
    pub fn error(&self) -> Option<&str> {
        match &self.phase {
            Phase::ConnectFailed { reason } | Phase::ConnectionLost { reason } => Some(reason),
            Phase::Idle | Phase::Connecting | Phase::AwaitingTrust | Phase::Connected => None,
        }
    }

    /// The OS window title: names the channel and server while connected, so the task bar and window
    /// switcher show where you are.
    pub fn window_title(&self, channel: Option<&str>) -> String {
        match (&self.phase, channel) {
            (Phase::Connected, Some(channel)) => format!("{channel} on {} - rumble", self.target_label()),
            (Phase::Connected, None) => format!("{} - rumble", self.target_label()),
            (Phase::Connecting, _) => format!("Connecting to {}… - rumble", self.target_label()),
            _ => "rumble".to_string(),
        }
    }
}

/// The current status (default when the global was never set, e.g. in tests that don't need it).
pub fn current(cx: &App) -> ConnectionStatus {
    cx.try_global::<ConnectionStatus>().cloned().unwrap_or_default()
}

pub fn begin_connecting(target: ConnectTarget, cx: &mut App) {
    cx.default_global::<ConnectionStatus>().begin(target);
}

pub fn cancel(cx: &mut App) {
    cx.default_global::<ConnectionStatus>().cancel();
}

pub fn apply_event(event: &NetEvent, cx: &mut App) {
    // Only touch the global (which notifies every observer) when the event can change it.
    let mut next = current(cx);
    next.apply(event);
    if next != current(cx) {
        cx.set_global(next);
    }
}

/// Re-renders the view whenever the status changes. Keep the returned `Subscription` alive.
pub fn observe<V: 'static>(cx: &mut Context<V>) -> Subscription {
    cx.observe_global::<ConnectionStatus>(|_, cx| cx.notify())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(label: &str) -> ConnectTarget {
        ConnectTarget { label: label.to_string(), favorite_id: Some(format!("id-{label}")) }
    }

    #[test]
    fn a_successful_attempt_goes_connecting_then_connected() {
        let mut status = ConnectionStatus::default();
        assert_eq!(status.status_line(None), None);
        status.begin(target("Home"));
        assert_eq!(status.status_line(None).as_deref(), Some("Connecting to Home…"));
        assert!(status.is_connecting_to("id-Home"));
        assert!(!status.is_connecting_to("id-Other"));
        status.apply(&NetEvent::ServerConnected { session: 1 });
        assert_eq!(status.phase, Phase::Connected);
        assert_eq!(status.status_line(Some("Lobby")).as_deref(), Some("Lobby on Home"));
        assert_eq!(status.window_title(Some("Lobby")), "Lobby on Home - rumble");
        assert!(!status.is_connecting_to("id-Home"));
    }

    #[test]
    fn a_failure_while_connecting_is_a_connect_failure_with_the_reason() {
        let mut status = ConnectionStatus::default();
        status.begin(target("Home"));
        status.apply(&NetEvent::ServerDisconnected { reason: Some("Wrong password.".into()) });
        assert_eq!(status.phase, Phase::ConnectFailed { reason: "Wrong password.".into() });
        assert_eq!(status.status_line(None).as_deref(), Some("Couldn't connect to Home"));
        assert_eq!(status.error(), Some("Wrong password."));
        assert_eq!(status.window_title(None), "rumble");
    }

    #[test]
    fn a_failure_after_connecting_is_a_lost_connection() {
        let mut status = ConnectionStatus::default();
        status.begin(target("Home"));
        status.apply(&NetEvent::ServerConnected { session: 1 });
        status.apply(&NetEvent::ServerDisconnected { reason: Some("Kicked.".into()) });
        assert_eq!(status.phase, Phase::ConnectionLost { reason: "Kicked.".into() });
        assert_eq!(status.status_line(None).as_deref(), Some("Disconnected from Home"));
    }

    #[test]
    fn a_clean_disconnect_or_cancel_clears_the_status() {
        let mut status = ConnectionStatus::default();
        status.begin(target("Home"));
        status.apply(&NetEvent::ServerDisconnected { reason: None });
        assert_eq!(status.phase, Phase::Idle);
        assert_eq!(status.status_line(None), None);

        status.begin(target("Home"));
        status.cancel();
        assert_eq!(status.phase, Phase::Idle);
        assert_eq!(status.error(), None);
    }

    #[test]
    fn an_untrusted_certificate_waits_for_the_user_and_a_retry_connects_again() {
        let mut status = ConnectionStatus::default();
        status.begin(target("Home"));
        status.apply(&NetEvent::WelcomeText("hi".into()));
        assert_eq!(status.phase, Phase::Connecting, "unrelated events change nothing");
        status.apply(&NetEvent::CertificateUntrusted {
            presented_cert_der: Vec::new(),
            presented_pin: mumble_client::tls::CertificatePin::from_digest(
                mumble_client::tls::PinAlgorithm::Sha256,
                &[0; 32],
            )
            .unwrap(),
            previous_pin: None,
            reason: Some(crate::net::UntrustedReason::UnknownIssuer),
            presented_is_valid: false,
            retry: crate::net::ConnectParams {
                host: "h".into(),
                port: 1,
                username: "u".into(),
                password: None,
                identity: None,
                udp_known_broken: false,
            },
        });
        assert_eq!(status.phase, Phase::AwaitingTrust);
        status.begin(target("Home"));
        assert_eq!(status.phase, Phase::Connecting);
    }

    /// WP-R02 part 2: a voice transport change (fallback, return, Force TCP) never touches the
    /// connection phase, whatever phase it arrives in.
    #[test]
    fn connection_status_ignores_transport_events() {
        use crate::net::{FallbackReason, TransportTransition, VoiceTransportState};
        let transport = NetEvent::VoiceTransportChanged {
            server: "h:1".into(),
            state: VoiceTransportState::Fallback(FallbackReason::CannotSendOrReceive),
            transition: Some(TransportTransition::FellBack { remember: true }),
        };
        let mut status = ConnectionStatus::default();
        status.begin(target("Home"));
        status.apply(&transport);
        assert_eq!(status.phase, Phase::Connecting);
        status.apply(&NetEvent::ServerConnected { session: 1 });
        let connected = status.phase.clone();
        status.apply(&transport);
        assert_eq!(status.phase, connected);
    }

    #[test]
    fn without_a_target_the_status_still_reads_naturally() {
        let mut status = ConnectionStatus::default();
        status.apply(&NetEvent::ServerConnected { session: 1 });
        assert_eq!(status.status_line(None).as_deref(), Some("Connected to the server"));
    }
}
