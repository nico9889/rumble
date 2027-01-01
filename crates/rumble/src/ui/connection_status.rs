//! Connection status as the user sees it (UX-03, STEP 9.5, review F03): which server a connection is for,
//! and whether it is in progress, waiting for a certificate decision, up, or failed.
//!
//! `state::ConnectionState` only knows connected/disconnected/error and has no server name — the network
//! bridge's events never carry one. This status adds what the UI needs on top of the same `NetEvent`
//! stream: [`begin_connecting`] records the target when the user clicks Connect (`ui::server_list`, or
//! Trust in `ui::cert_trust`), and the event loop (`event_loop.rs`) folds every event through [`apply_event`].
//!
//! Kept as a `gpui::Global` because three windows read it (main window title and status line, Server List
//! rows and error, the compose placeholder via the roster), and none of them owns the others. Views that
//! show it call [`observe`] so they re-render when it changes. The fold itself ([`ConnectionStatus::apply`])
//! is plain data, tested without gpui.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, Context, Global, Subscription};

use crate::net::{DisconnectCause, NetEvent};
use crate::servers::{AccessTokens, Favorite, NewFavorite};

/// What the connection is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectTarget {
    /// The server as this attempt uses it. `id` is the favorite's, `None` for a server that is not saved. `password` is
    /// there only if it is not the saved one: a server that is not saved, or a correction.
    pub server: Rc<NewFavorite>,
    /// Whether a correction of a favorite is saved once the server accepts it; `None` without a correction.
    pub remember: Option<bool>,
    /// The access tokens in use.
    pub tokens: AccessTokens,
    /// The saved access tokens could not be read when connecting: there are others than the ones in use.
    pub unread_tokens: bool,
}

impl ConnectTarget {
    pub fn new(server: NewFavorite) -> Self {
        Self { server: Rc::new(server), remember: None, tokens: AccessTokens::default(), unread_tokens: false }
    }

    /// A target for tests, saved as "id-" and its name.
    #[cfg(test)]
    pub fn test(name: &str) -> Self {
        Self::new(NewFavorite {
            id: Some(format!("id-{name}")),
            name: name.to_string(),
            host: "h.example".to_string(),
            port: 64738,
            username: "me".to_string(),
            password: None,
            url: None,
            identity_path: None,
        })
    }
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
    /// An established connection dropped and the network thread is getting it back. `next_attempt` is `None` while an
    /// attempt runs.
    Reconnecting { reason: String, next_attempt: Option<Instant> },
    /// An established connection ended with a reason (kicked, server gone, ping timeout, ...) and stays so.
    ConnectionLost { reason: String },
}

/// Names one attempt that waits for the Keychain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preparation(u64);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionStatus {
    /// Of the connection that the network thread knows. What the user sees is [`Self::shown_phase`].
    pub phase: Phase,
    /// The last target the user connected to; kept after a failure so the error can name it.
    pub target: Option<ConnectTarget>,
    /// The attempt that waits for the Keychain to give its password or identity. Until then `phase` and `target` are still
    /// about the connection before it, if there is one.
    preparing: Option<(Preparation, ConnectTarget)>,
    /// Counts the attempts that waited.
    prepared: u64,
}

impl Global for ConnectionStatus {}

impl ConnectionStatus {
    /// The user started a connection attempt to `target` (also a retry after trusting a certificate).
    pub fn begin(&mut self, target: ConnectTarget) {
        self.target = Some(target);
        self.phase = Phase::Connecting;
        self.preparing = None;
    }

    /// The phase to show: an attempt that waits for the Keychain is as much an attempt as one that waits for the server.
    pub fn shown_phase(&self) -> &Phase {
        if self.preparing.is_some() { &Phase::Connecting } else { &self.phase }
    }

    fn shown_target(&self) -> Option<&ConnectTarget> {
        self.preparing.as_ref().map(|(_, target)| target).or(self.target.as_ref())
    }

    pub fn is_preparing(&self, preparation: Preparation) -> bool {
        self.preparing.as_ref().is_some_and(|(present, _)| *present == preparation)
    }

    pub fn is_preparing_any(&self) -> bool {
        self.preparing.is_some()
    }

    /// The user cancelled an attempt (or rejected a certificate): back to idle, no error.
    pub fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }

    /// Folds one network event. Events that say nothing about the connection itself are ignored.
    pub fn apply(&mut self, event: &NetEvent) {
        match event {
            NetEvent::ServerConnected { .. } => self.phase = Phase::Connected,
            NetEvent::ServerDisconnected { cause: DisconnectCause::ByUser, .. } => self.phase = Phase::Idle,
            NetEvent::ServerDisconnected { cause, retry_in } => {
                let reason = cause.text().unwrap_or_default();
                self.phase = match (&self.phase, retry_in) {
                    (Phase::Connected | Phase::Reconnecting { .. }, Some(delay)) => {
                        Phase::Reconnecting { reason, next_attempt: Some(Instant::now() + *delay) }
                    }
                    // From the connection that the attempt the user just started replaced.
                    (_, Some(_)) => return,
                    (Phase::Connected | Phase::Reconnecting { .. }, None) => Phase::ConnectionLost { reason },
                    (_, None) => Phase::ConnectFailed { reason },
                };
            }
            NetEvent::Reconnecting => {
                if let Phase::Reconnecting { next_attempt, .. } = &mut self.phase {
                    *next_attempt = None;
                }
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
            | NetEvent::BanList(_)
            | NetEvent::AccessRules(_)
            | NetEvent::RegisteredNames(_)
            | NetEvent::RegisteredUsers(_)
            | NetEvent::TextMessage(_)
            | NetEvent::ServerConfig(_)
            | NetEvent::VoiceUnavailable { .. }
            | NetEvent::VoiceTransportChanged { .. }
            | NetEvent::TalkingChanged { .. }
            | NetEvent::SpeakingWhileMuted
            | NetEvent::WelcomeText(_)
            | NetEvent::VoiceLimited { .. }
            | NetEvent::Recording(_)
            | NetEvent::RecordingRefused(_) => {}
        }
    }

    pub fn is_reconnecting(&self) -> bool {
        matches!(self.phase, Phase::Reconnecting { .. })
    }

    /// The server the user is connected to, also while a lost connection is made again.
    pub fn connected_target(&self) -> Option<&ConnectTarget> {
        let connected = matches!(self.phase, Phase::Connected | Phase::Reconnecting { .. });
        self.target.as_ref().filter(|_| connected)
    }

    /// The server to offer for saving: connected, and not a favorite.
    pub fn unsaved_server(&self) -> Option<&Rc<NewFavorite>> {
        self.connected_target().map(|target| &target.server).filter(|server| server.id.is_none())
    }

    fn target_label(&self) -> &str {
        self.shown_target().map_or("the server", |t| t.server.name.as_str())
    }

    /// Whether the attempt for the favorite `favorite_id` is in progress (Server List row state).
    pub fn is_connecting_to(&self, favorite_id: &str) -> bool {
        *self.shown_phase() == Phase::Connecting && self.shown_target().and_then(|t| t.server.id.as_deref()) == Some(favorite_id)
    }

    /// One line for the main window's title bar, or `None` when there is nothing to say (idle).
    /// `channel` is the local user's current channel, if known.
    pub fn status_line(&self, channel: Option<&str>) -> Option<String> {
        let server = self.target_label();
        match self.shown_phase() {
            Phase::Idle => None,
            Phase::Connecting => Some(format!("Connecting to {server}…")),
            Phase::AwaitingTrust => Some(format!("Waiting for you to trust the certificate of {server}")),
            Phase::Connected => Some(match channel {
                Some(channel) => format!("{channel} on {server}"),
                None => format!("Connected to {server}"),
            }),
            Phase::ConnectFailed { .. } => Some(format!("Couldn't connect to {server}")),
            Phase::Reconnecting { .. } => Some("Connection lost".to_string()),
            Phase::ConnectionLost { .. } => Some(format!("Disconnected from {server}")),
        }
    }

    /// The failure reason to show next to [`Self::status_line`], if the last attempt or connection failed.
    pub fn error(&self) -> Option<&str> {
        match self.shown_phase() {
            Phase::ConnectFailed { reason } | Phase::ConnectionLost { reason } => Some(reason),
            Phase::Idle | Phase::Connecting | Phase::AwaitingTrust | Phase::Connected | Phase::Reconnecting { .. } => None,
        }
    }

    /// While a lost connection is being made again, what happens next: "Next attempt in 5 s". `now` is a parameter for
    /// the tests.
    pub fn reconnection_line(&self, now: Instant) -> Option<String> {
        let Phase::Reconnecting { next_attempt, .. } = self.shown_phase() else { return None };
        Some(match next_attempt {
            // Rounded up, so that it never says 0 while still waiting.
            Some(at) => format!("Next attempt in {} s", at.saturating_duration_since(now).as_millis().div_ceil(1000).max(1)),
            None => "Reconnecting…".to_string(),
        })
    }

    /// The OS window title: names the channel and server while connected, so the task bar and window
    /// switcher show where you are.
    pub fn window_title(&self, channel: Option<&str>) -> String {
        match (self.shown_phase(), channel) {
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

/// Which server the connection is to, as `net::server_key` names it.
pub fn connected_server_key(cx: &App) -> Option<String> {
    let status = cx.try_global::<ConnectionStatus>()?;
    status.connected_target().map(|target| crate::net::server_key(&target.server.host, target.server.port))
}

pub fn begin_connecting(target: ConnectTarget, cx: &mut App) {
    cx.default_global::<ConnectionStatus>().begin(target);
}

/// The user started an attempt that waits for the Keychain first. It ends with [`begin_connecting`] or
/// [`stop_preparing`], or when the user turns to another server.
pub fn prepare(target: ConnectTarget, cx: &mut App) -> Preparation {
    let status = cx.default_global::<ConnectionStatus>();
    status.prepared += 1;
    let preparation = Preparation(status.prepared);
    status.preparing = Some((preparation, target));
    preparation
}

/// Ends the attempt that waits for the Keychain, if there is one. Returns whether there was.
pub fn stop_preparing(cx: &mut App) -> bool {
    current(cx).is_preparing_any() && cx.default_global::<ConnectionStatus>().preparing.take().is_some()
}

/// The Keychain did not give what the attempt needs. With a connection that lasts, only the place where the user asked for
/// the attempt can say so.
pub fn preparation_failed(reason: String, cx: &mut App) {
    let status = cx.default_global::<ConnectionStatus>();
    if let Some((_, target)) = status.preparing.take().filter(|_| status.connected_target().is_none()) {
        status.target = Some(target);
        status.phase = Phase::ConnectFailed { reason };
    }
}

/// Takes the correction that is to be saved now that the server accepted it. The entered password does not stay here.
pub fn take_correction(cx: &mut App) -> Option<ConnectTarget> {
    let target = current(cx).target.filter(|target| target.remember.is_some() && target.server.id.is_some())?;
    let accepted = NewFavorite { password: None, ..NewFavorite::clone(&target.server) };
    cx.default_global::<ConnectionStatus>().target = Some(ConnectTarget { tokens: target.tokens.clone(), unread_tokens: target.unread_tokens, ..ConnectTarget::new(accepted) });
    target.remember.filter(|remember| *remember).map(|_| target)
}

/// The server connected to was saved as `favorite`.
pub fn saved_as(favorite: &Favorite, cx: &mut App) {
    if let Some(target) = &mut cx.default_global::<ConnectionStatus>().target {
        let saved = NewFavorite { id: Some(favorite.id.clone()), name: favorite.name.clone(), password: None, ..NewFavorite::clone(&target.server) };
        *target = ConnectTarget { tokens: std::mem::take(&mut target.tokens), unread_tokens: target.unread_tokens, ..ConnectTarget::new(saved) };
    }
}

/// The user changed the access tokens of the server they are connected to.
pub fn set_tokens(tokens: AccessTokens, cx: &mut App) {
    if let Some(target) = &mut cx.default_global::<ConnectionStatus>().target {
        target.tokens = tokens;
    }
}

/// The tokens in use are now all the saved ones.
pub fn tokens_saved(cx: &mut App) {
    if let Some(target) = &mut cx.default_global::<ConnectionStatus>().target {
        target.unread_tokens = false;
    }
}

pub fn cancel(cx: &mut App) {
    cx.default_global::<ConnectionStatus>().cancel();
}

pub fn apply_event(event: &NetEvent, cx: &mut App) {
    // Only touch the global (which notifies every observer) when the event can change it.
    let mut next = current(cx);
    next.apply(event);
    if next != current(cx) {
        let waiting = matches!(next.phase, Phase::Reconnecting { next_attempt: Some(_), .. });
        cx.set_global(next);
        if waiting {
            count_down(cx);
        }
    }
}

/// Notifies the observers every second for as long as the current wait for the next attempt lasts.
fn count_down(cx: &mut App) {
    let phase = current(cx).phase;
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        let still_waiting = cx.update(|cx| {
            let same = current(cx).phase == phase;
            if same {
                cx.refresh_windows();
            }
            same
        });
        if !still_waiting {
            break;
        }
    })
    .detach();
}

/// Re-renders the view whenever the status changes. Keep the returned `Subscription` alive.
pub fn observe<V: 'static>(cx: &mut Context<V>) -> Subscription {
    cx.observe_global::<ConnectionStatus>(|_, cx| cx.notify())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(label: &str) -> ConnectTarget {
        ConnectTarget::test(label)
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
        status.apply(&NetEvent::ServerDisconnected { cause: DisconnectCause::Unreachable("Wrong password.".into()), retry_in: None });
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
        status.apply(&NetEvent::ServerDisconnected { cause: DisconnectCause::Lost(Some("Kicked.".into())), retry_in: None });
        assert_eq!(status.phase, Phase::ConnectionLost { reason: "Kicked.".into() });
        assert_eq!(status.status_line(None).as_deref(), Some("Disconnected from Home"));
    }

    #[test]
    fn a_lost_connection_counts_down_to_the_next_attempt() {
        let lost = |retry_in| NetEvent::ServerDisconnected { cause: DisconnectCause::Lost(None), retry_in };
        let mut status = ConnectionStatus::default();
        status.begin(ConnectTarget::test("Home"));
        status.apply(&lost(Some(Duration::from_secs(4))));
        assert_eq!(status.phase, Phase::Connecting, "that is about the connection this attempt replaced");

        status.apply(&NetEvent::ServerConnected { session: 1 });
        status.apply(&lost(Some(Duration::from_secs(4))));
        assert!(status.is_reconnecting());
        assert_eq!(status.status_line(None).as_deref(), Some("Connection lost"));
        let Phase::Reconnecting { next_attempt: Some(at), .. } = status.phase else { panic!("{:?}", status.phase) };
        assert_eq!(status.reconnection_line(at - Duration::from_millis(3100)).as_deref(), Some("Next attempt in 4 s"));
        assert_eq!(status.reconnection_line(at + Duration::from_secs(1)).as_deref(), Some("Next attempt in 1 s"), "never 0");

        status.apply(&NetEvent::Reconnecting);
        assert_eq!(status.reconnection_line(at).as_deref(), Some("Reconnecting…"));
        status.apply(&lost(None));
        assert_eq!(status.phase, Phase::ConnectionLost { reason: "The server closed the connection.".into() });
        assert_eq!(status.reconnection_line(at), None);
    }

    #[test]
    fn only_an_unsaved_server_that_is_connected_can_be_added() {
        let mut status = ConnectionStatus::default();
        let saved = ConnectTarget::test("Home");
        let unsaved = ConnectTarget::new(NewFavorite { id: None, ..NewFavorite::clone(&saved.server) });
        status.begin(unsaved);
        assert!(status.unsaved_server().is_none(), "not connected yet");
        status.apply(&NetEvent::ServerConnected { session: 1 });
        assert!(status.unsaved_server().is_some());
        status.begin(saved);
        status.apply(&NetEvent::ServerConnected { session: 1 });
        assert!(status.unsaved_server().is_none());
    }

    #[test]
    fn a_clean_disconnect_or_cancel_clears_the_status() {
        let mut status = ConnectionStatus::default();
        status.begin(target("Home"));
        status.apply(&NetEvent::ServerDisconnected { cause: DisconnectCause::ByUser, retry_in: None });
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
                tokens: AccessTokens::default(),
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
