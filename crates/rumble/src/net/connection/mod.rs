//! A connection that is up, from the end of the handshake to its end.

mod commands;
mod messages;
mod voice_link;

use std::net::SocketAddr;

use mumble_client::connect::Timeouts;
use mumble_client::connection::{Connection, Event, SendError};
use mumble_client::handshake::HandshakeOutcome;
use mumble_client::mumble_proto::tcp::{ChannelState, UserState};
use mumble_client::permissions::Permissions;
use mumble_client::ping;
use mumble_client::tcp::MessageType;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UdpSocket;
use tokio::time::Instant as ClockInstant;

use crate::net::access_rules::RulesQuestions;
use crate::net::bans::BanQuestions;
use crate::net::command::ConnectionCommand;
use crate::net::connection_report::{Latency, ServerFacts};
use crate::net::event::NetEvent;
use crate::net::reconnect::{DisconnectCause, LastChannel, ListenedChannel, OwnChannels};
use crate::net::start::{AudioHandles, Carried, SelfAudioState};
use crate::net::voice::{Transport, VoiceSetup};
use crate::net::PacketCount;
use voice_link::VoiceLink;

/// How many events may wait for the interface before a connection stops reading from the server. TCP then holds the server
/// back. The channel itself has no limit: a full one would stop the voice and the pings, and for good if the interface was
/// waiting for the network thread to end.
const MAX_WAITING_EVENTS: usize = 256;

/// How often a connection that stopped reading looks whether the interface has caught up.
const CATCH_UP_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// Runs a connection from the end of the handshake to its end: reports it as established, starts the voice, replays the
/// channels and users of the handshake, goes back to where the user was, then runs until the server closes the connection,
/// an error occurs, or the task is aborted. Generic over the transport so that a test can use `tokio::io::duplex`.
pub(super) async fn drive_connection<S: AsyncRead + AsyncWrite + Unpin>(
    mut connection: Connection<S>,
    mut outcome: HandshakeOutcome,
    events: &async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    voice_setup: Option<VoiceSetup>,
    carried: &mut Carried,
    audio: AudioHandles,
) -> DisconnectCause {
    // Where the previous connection to this server left the user, if this one replaces it.
    let return_to = carried.channel.take();
    let listen_to = std::mem::take(&mut carried.listened);
    let my_session = outcome.session;
    let server_facts = ServerFacts::new(outcome.server_version.as_ref(), outcome.max_bandwidth);
    let peer = voice_setup.as_ref().map(|setup| setup.peer);

    report_established(&outcome, events).await;
    let mut voice = VoiceLink::start(voice_setup, &mut outcome, server_facts.max_bandwidth(), carried, audio, events).await;
    send_self_audio(&mut connection, my_session, carried.self_audio).await;
    let own_channels = replay_roster(my_session, outcome.channel_states, outcome.user_states, voice.as_mut(), events).await;
    go_back(&mut connection, my_session, &own_channels, return_to, &listen_to).await;

    let mut running = RunningConnection {
        connection,
        events,
        carried,
        my_session,
        peer,
        server_facts,
        own_channels,
        removed: None,
        ban_questions: BanQuestions::default(),
        rules_questions: RulesQuestions::default(),
        pings: Pings::start(),
        voice,
    };
    let reason = running.run(&connection_commands).await;

    tracing::debug!("disconnected: {}", reason.as_deref().unwrap_or("clean disconnect"));
    running.carried.channel = running.own_channels.last();
    running.carried.listened = running.own_channels.listened();
    running.removed.unwrap_or(DisconnectCause::Lost(reason))
}

/// Tells the interface that the connection is up, and what the end of the handshake said.
async fn report_established(outcome: &HandshakeOutcome, events: &async_channel::Sender<NetEvent>) {
    let _ = events.send(NetEvent::ServerConnected { session: outcome.session }).await;
    if let Some(welcome_text) = outcome.welcome_text.as_deref().filter(|text| !text.is_empty()) {
        let _ = events.send(NetEvent::WelcomeText(welcome_text.to_string())).await;
    }
    // A `uint64` here only: every permission fits in the 32 bits `PermissionQuery` uses.
    if let Some(bits) = outcome.permissions {
        let permissions = Permissions::from_bits((bits & u64::from(u32::MAX)) as u32);
        let _ = events.send(NetEvent::PermissionsGranted { channel_id: 0, permissions }).await;
    }
}

/// The server keeps no mute state across sessions: tell it right away, before the roster burst, so other users never see
/// this user unmuted. A failed send also breaks `next_event` later, which reports the disconnect.
async fn send_self_audio<S: AsyncRead + AsyncWrite + Unpin>(connection: &mut Connection<S>, my_session: u32, self_audio: SelfAudioState) {
    if self_audio.mute || self_audio.deaf {
        let user_state = UserState {
            session: Some(my_session),
            self_mute: Some(self_audio.mute || self_audio.deaf),
            self_deaf: Some(self_audio.deaf),
            ..Default::default()
        };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to send the initial self-mute state: {e}");
        }
    }
}

/// Hands on the channels and users the handshake announced. Returns the user's own channels among them.
async fn replay_roster(
    my_session: u32,
    channel_states: Vec<ChannelState>,
    user_states: Vec<UserState>,
    mut voice: Option<&mut VoiceLink<'_>>,
    events: &async_channel::Sender<NetEvent>,
) -> OwnChannels {
    let mut own_channels = OwnChannels::default();
    for channel_state in channel_states {
        own_channels.channel_state(&channel_state);
        let _ = events.send(NetEvent::ChannelState(channel_state)).await;
    }
    for user_state in user_states {
        if user_state.session == Some(my_session) {
            own_channels.user_state(&user_state);
        }
        if let Some(voice) = voice.as_mut() {
            voice.user_announced(&user_state);
        }
        let _ = events.send(NetEvent::UserState(user_state)).await;
    }
    let _ = events.send(NetEvent::InitialSyncComplete).await;
    own_channels
}

/// Asks for the channel the user was in and for the ones they listened to, if this connection replaces another.
async fn go_back<S: AsyncRead + AsyncWrite + Unpin>(
    connection: &mut Connection<S>,
    my_session: u32,
    own_channels: &OwnChannels,
    return_to: Option<LastChannel>,
    listen_to: &[ListenedChannel],
) {
    if let Some(last) = return_to.filter(|last| own_channels.should_return_to(last)) {
        let user_state = UserState { session: Some(my_session), channel_id: Some(last.id), ..Default::default() };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to ask for the previous channel: {e}");
        }
    }
    if let Some(listening) = own_channels.listen_again(listen_to) {
        let user_state = UserState { session: Some(my_session), ..listening };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to ask for the listened channels: {e}");
        }
    }
}

/// A connection that is up, and what it keeps until it ends.
struct RunningConnection<'a, S> {
    connection: Connection<S>,
    events: &'a async_channel::Sender<NetEvent>,
    /// Kept up to date for the connection that replaces this one.
    carried: &'a mut Carried,
    my_session: u32,
    peer: Option<SocketAddr>,
    server_facts: ServerFacts,
    own_channels: OwnChannels,
    /// Set by a kick or ban, which the server follows by closing the connection.
    removed: Option<DisconnectCause>,
    ban_questions: BanQuestions,
    rules_questions: RulesQuestions,
    pings: Pings,
    /// `None` for the whole connection if the voice could not start.
    voice: Option<VoiceLink<'a>>,
}

/// The pings of a connection, and what their answers tell.
///
/// The TCP ping goes out every 5 s, the first one 5 s after the start; a tick that finds `ping::MAX_IN_FLIGHT_PINGS`
/// unanswered, as many as the original client allows, ends the connection. This catches a peer that vanished without
/// closing the socket, which the system would only notice minutes later. A late tick (stalled process) is delayed, not
/// burst, so a stall cannot count several pings at once and drop a healthy server. The voice pings go with it.
struct Pings {
    keepalive: ping::KeepAlive,
    /// The number of the last ping, which its answer brings back.
    timestamp: u64,
    tcp: Latency,
    udp: Latency,
    /// The server's count of the voice packets that reached it.
    received_by_server: PacketCount,
}

impl Pings {
    fn start() -> Self {
        Self {
            keepalive: ping::KeepAlive::new(&Timeouts::default()),
            timestamp: 0,
            tcp: Latency::default(),
            udp: Latency::default(),
            received_by_server: PacketCount::default(),
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> RunningConnection<'_, S> {
    /// Runs until the connection ends. Returns why; `None` when the server closed it properly.
    async fn run(&mut self, commands: &async_channel::Receiver<ConnectionCommand>) -> Option<String> {
        let mut voice_pump_timer = tokio::time::interval(std::time::Duration::from_millis(crate::audio::FRAME_MS));
        voice_pump_timer.tick().await;
        let mut datagram = [0u8; 2048];

        loop {
            let interface_is_behind = self.events.len() >= MAX_WAITING_EVENTS;
            if interface_is_behind {
                // A pong could be among what is not read now: its absence says nothing about the server.
                self.pings.keepalive.on_pong();
            }
            // `biased;`: the arms are polled in the order written, not at random. The voice pump comes first: it is ready
            // at most once per period, so it cannot starve the others, and a busy TCP stream cannot delay it. `next_event`
            // comes before the keep-alive tick, so a pong that has already arrived is counted before a tick that would
            // otherwise find it missing (librumble's `ping` docs). What is awaited here is cancel-safe; the methods run
            // once their arm has been chosen, and are never cancelled by another one.
            let handled = tokio::select! {
                biased;
                _ = voice_pump_timer.tick(), if self.voice.is_some() => self.pump_voice(interface_is_behind).await,
                () = tokio::time::sleep(CATCH_UP_POLL), if interface_is_behind => Ok(()),
                event = self.connection.next_event(), if !interface_is_behind => match event {
                    Ok(Event::Message(message)) => self.message(*message).await,
                    Ok(Event::Closed) => return None,
                    Err(e) => return Some(e.to_string()),
                },
                tick = self.pings.keepalive.tick() => match tick {
                    ping::Tick::Ping => self.ping().await,
                    ping::Tick::Dead { unanswered } => {
                        tracing::warn!(unanswered, "server stopped answering TCP pings");
                        return Some("Server is not responding to TCP pings.".to_string());
                    }
                },
                received = next_datagram(self.voice.as_ref().map(|voice| &voice.socket), &mut datagram) => match received {
                    Ok(length) => self.voice_packet(&datagram[..length], Transport::Udp).await,
                    // Never fatal to the connection: the TCP control channel is unaffected.
                    Err(e) => {
                        tracing::warn!("UDP recv failed: {e}");
                        Ok(())
                    }
                },
                command = commands.recv() => match command {
                    Ok(command) => self.command(command).await,
                    Err(_) => Ok(()),
                },
            };
            if let Err(e) = handled {
                return Some(e.to_string());
            }
        }
    }

    async fn pump_voice(&mut self, interface_is_behind: bool) -> Result<(), SendError> {
        match self.voice.as_mut() {
            Some(voice) => voice.pump(&mut self.connection, &self.carried.options, interface_is_behind).await,
            None => Ok(()),
        }
    }

    async fn voice_packet(&mut self, packet: &[u8], transport: Transport) -> Result<(), SendError> {
        match self.voice.as_mut() {
            Some(voice) => voice.incoming(&mut self.connection, packet, transport, &mut self.pings.udp).await,
            None => Ok(()),
        }
    }

    /// The voice pings go first, so the reply to this TCP ping usually counts them.
    async fn ping(&mut self) -> Result<(), SendError> {
        self.pings.timestamp += 1;
        let timestamp = self.pings.timestamp;
        if let Some(voice) = self.voice.as_mut() {
            voice.ping(&mut self.connection, timestamp, &mut self.pings.udp).await?;
        }
        let stats = self.voice.as_ref().map(|voice| voice.path.ping_stats()).unwrap_or_default();
        self.pings.tcp.sent(timestamp, ClockInstant::now());
        self.connection.send_ping(timestamp, &stats).await
    }
}

/// The next voice datagram; waits forever if the connection has no voice.
async fn next_datagram(socket: Option<&UdpSocket>, buffer: &mut [u8]) -> std::io::Result<usize> {
    match socket {
        Some(socket) => socket.recv(buffer).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
pub(in crate::net) mod tests {
    use mumble_client::handshake;
    use mumble_client::message::Message;
    use mumble_client::mumble_proto::tcp::{self, BanList, ChannelRemove, PermissionDenied, PermissionQuery, RequestBlob, UserList, UserRemove};

    use super::*;
    use crate::audio::levels::OutputVolume;
    use crate::net::access_rules::{RulesAnswer, RulesChange};
    use crate::net::bans::BanChange;
    use crate::net::channel_edit::{ChannelEdit, NewChannel};
    use crate::net::command::{ContentRequest, MuteChange, StatsScope, UserContent};
    use crate::net::listening::listening_volume;
    use crate::net::reconnect::{LastChannel, ListenedChannel};
    use crate::net::registered_users::RegistrationChange;
    use crate::net::registered_users::RegisteredUser;
    use crate::net::user_stats::UserStats;
    use crate::net::voice::{TransmitMode, TransportStart, VoiceOptions, VoiceTransportState};
    use crate::net::{NewBan, Token};
    use crate::servers::AccessTokens;

    pub(in crate::net) fn test_client_info() -> handshake::ClientInfo {
        handshake::ClientInfo { release: "rumble-test".into(), os: "Linux".into(), os_version: "6.0".into(), ..Default::default() }
    }

    pub(in crate::net) fn test_credentials() -> handshake::Credentials {
        handshake::Credentials::new("rumble-test")
    }

    /// A commands receiver with its sender kept alive for the test's duration — `drive_connection`'s
    /// `select!` would otherwise see an immediately-`Err` `recv()` on a closed channel and spin.
    pub(in crate::net) fn test_connection_commands() -> (async_channel::Sender<ConnectionCommand>, async_channel::Receiver<ConnectionCommand>)
    {
        async_channel::unbounded()
    }

    pub(in crate::net) fn disconnected(cause: DisconnectCause) -> NetEvent {
        NetEvent::ServerDisconnected { cause, retry_in: None }
    }

    /// One connection as [`keep_connected`] runs it without reconnection: the cause as the last event.
    pub(in crate::net) async fn drive_connection<S: AsyncRead + AsyncWrite + Unpin>(
        connection: Connection<S>,
        outcome: HandshakeOutcome,
        events: &async_channel::Sender<NetEvent>,
        commands: async_channel::Receiver<ConnectionCommand>,
        voice_setup: Option<VoiceSetup>,
        mut carried: Carried,
        audio: AudioHandles,
    ) {
        let cause = super::drive_connection(connection, outcome, events, commands, voice_setup, &mut carried, audio).await;
        events.send(disconnected(cause)).await.unwrap();
    }

    pub(in crate::net) fn test_carried() -> Carried {
        Carried { options: VoiceOptions::default(), auto_reconnect: false, ..Carried::test() }
    }

    pub(in crate::net) fn no_audio() -> AudioHandles {
        AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }
    }

    /// Dead-connection detection: a server that keeps the socket open but stops answering TCP pings is
    /// dropped after `ping::MAX_IN_FLIGHT_PINGS` unanswered pings, like the original client. Runs on
    /// tokio's paused clock, so the ~25 s of ping intervals take no real time.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_disconnects_when_tcp_pings_go_unanswered() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            // Swallow every ping without answering, until the client hangs up.
            let mut pings = 0u32;
            while mumble_client::tcp::read_frame(&mut server_io).await.is_ok() {
                pings += 1;
            }
            pings
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, no_audio()).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(
            events_rx.recv().await.unwrap(),
            disconnected(DisconnectCause::Lost(Some("Server is not responding to TCP pings.".to_string())))
        );
        assert_eq!(server.await.unwrap(), ping::MAX_IN_FLIGHT_PINGS);
    }

    /// The other half of the keep-alive rule: a server that answers every ping stays connected well past
    /// the 25 s at which a silent one is dropped (`KeepAlive::on_pong` on every received `Ping`). Paused
    /// clock, like the test above.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_stays_connected_while_the_server_answers_pings() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            // Answer 12 pings (one minute of keep-alive), then hang up cleanly.
            let mut answered = 0u32;
            while answered < 12 {
                let frame = mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
                if frame.type_id == mumble_client::tcp::MessageType::Ping as u16 {
                    mumble_client::message::write_message(
                        &mut server_io,
                        mumble_client::tcp::MessageType::Ping,
                        &mumble_client::mumble_proto::tcp::Ping::default(),
                    )
                    .await
                    .unwrap();
                    answered += 1;
                }
            }
            answered
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, no_audio()).await;

        assert_eq!(server.await.unwrap(), 12);
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    #[tokio::test]
    async fn drive_connection_replies_to_an_unexpected_crypt_setup_shape_over_tcp() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate

            // The handshake's initial key exchange (§6.1 point 4 shape 1) -- must arrive before
            // `ServerSync` to be captured into `HandshakeOutcome::crypt_setup` (`handshake.rs`'s own
            // read loop only accumulates state before that point).
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::CryptSetup,
                &mumble_client::mumble_proto::tcp::CryptSetup {
                    key: Some(vec![1u8; 16]),
                    client_nonce: Some(vec![2u8; 16]),
                    server_nonce: Some(vec![3u8; 16]),
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            // §6.1 point 4 shape 3: neither `key`+`client_nonce`+`server_nonce` nor just
            // `server_nonce` -- an all-empty `CryptSetup` classifies as `UnexpectedShape`, which the
            // client should answer with its own current encrypt IV as `client_nonce`.
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::CryptSetup,
                &mumble_client::mumble_proto::tcp::CryptSetup::default(),
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::CryptSetup(reply) => {
                    assert!(reply.key().is_none());
                    assert!(reply.server_nonce().is_none());
                    assert_eq!(reply.client_nonce().map(<[u8]>::len), Some(16));
                }
                other => panic!("expected a CryptSetup reply, got {other:?}"),
            }

            drop(server_io);
        });

        // Deliberately *not* awaited here: the server task blocks on reading the client's reply,
        // which only `drive_connection` below produces -- awaiting it now (before that runs) would
        // deadlock. `tokio::spawn` already started it running concurrently in the background; it's
        // joined below, once `drive_connection` has actually had a chance to react.
        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        let voice_setup = VoiceSetup { peer: "127.0.0.1:0".parse().unwrap() };
        drive_connection(connection, outcome, &events_tx, commands_rx, Some(voice_setup), Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        // WP-R02 part 2: the voice path reports the transport it starts on.
        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::VoiceTransportChanged { server: String::new(), state: VoiceTransportState::Udp { confirmed: false }, transition: None }
        );
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    #[tokio::test]
    async fn drive_connection_reports_connect_then_clean_disconnect() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io); // clean EOF
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// Bugfix: `ServerSync.welcome_text` (already decoded by `librumble` into `HandshakeOutcome`, never
    /// read by `rumble` before this) must surface as a `NetEvent::WelcomeText`, right after
    /// `ServerConnected`.
    #[tokio::test]
    async fn drive_connection_reports_a_nonempty_welcome_text_from_the_handshake() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync {
                    session: Some(7),
                    welcome_text: Some("<b>hi</b>".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::WelcomeText("<b>hi</b>".to_string()));
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// An empty (but present, `Some("")`) welcome text must not produce a `NetEvent::WelcomeText` at
    /// all — mirrors the original client's own `!str.isEmpty()` guard (`Messages.cpp:137`/`202`).
    #[tokio::test]
    async fn drive_connection_does_not_report_an_empty_welcome_text() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), welcome_text: Some(String::new()), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        // No WelcomeText in between — straight to InitialSyncComplete.
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// `ServerConfig.welcome_text` (arriving over the ongoing connection, not just the handshake) must
    /// also surface — the original client reads it from both places (`msgServerSync`/`msgServerConfig`).
    #[tokio::test]
    async fn drive_connection_reports_a_welcome_text_arriving_via_server_config() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerConfig,
                &mumble_client::mumble_proto::tcp::ServerConfig { welcome_text: Some("hello".to_string()), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::WelcomeText("hello".to_string()));
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerConfig(config) => assert_eq!(config.welcome_text.as_deref(), Some("hello")),
            other => panic!("expected ServerConfig, got {other:?}"),
        }
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    #[tokio::test]
    async fn drive_connection_reports_disconnect_with_a_reason_on_stream_error() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync {
                    session: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            // A frame tagged as a known, decoded type (`Ping`) whose payload isn't valid protobuf:
            // triggers `MessageError::Decode`, unlike a mid-frame EOF (which `next_event` treats as a
            // clean `Closed`, not an error).
            mumble_client::tcp::write_frame(&mut server_io, mumble_client::tcp::MessageType::Ping as u16, &[0xFF, 0xFF])
                .await
                .unwrap();
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::ServerConnected { session: 1 }
        );
        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::InitialSyncComplete
        );
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerDisconnected { cause: DisconnectCause::Lost(Some(_)), .. } => {}
            other => panic!("expected ServerDisconnected with a reason, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn drive_connection_replays_the_initial_handshake_roster_burst() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ChannelState,
                &mumble_client::mumble_proto::tcp::ChannelState {
                    channel_id: Some(0),
                    name: Some("Root".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::UserState,
                &mumble_client::mumble_proto::tcp::UserState {
                    session: Some(7),
                    name: Some("alice".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        match events_rx.recv().await.unwrap() {
            NetEvent::ChannelState(cs) => assert_eq!(cs.name.as_deref(), Some("Root")),
            other => panic!("expected ChannelState, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::UserState(us) => assert_eq!(us.name.as_deref(), Some("alice")),
            other => panic!("expected UserState, got {other:?}"),
        }
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    #[tokio::test]
    async fn drive_connection_forwards_live_roster_and_permission_denied_updates() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::UserState,
                &mumble_client::mumble_proto::tcp::UserState { session: Some(9), channel_id: Some(3), ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::UserRemove,
                &mumble_client::mumble_proto::tcp::UserRemove { session: 9, ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ChannelRemove,
                &mumble_client::mumble_proto::tcp::ChannelRemove { channel_id: 3 },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::PermissionDenied,
                &mumble_client::mumble_proto::tcp::PermissionDenied { reason: Some("no".into()), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        match events_rx.recv().await.unwrap() {
            NetEvent::UserState(us) => assert_eq!(us.channel_id, Some(3)),
            other => panic!("expected UserState, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::UserRemove(ur) => assert_eq!(ur.session, 9),
            other => panic!("expected UserRemove, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::ChannelRemove(cr) => assert_eq!(cr.channel_id, 3),
            other => panic!("expected ChannelRemove, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::PermissionDenied(pd) => assert_eq!(pd.reason.as_deref(), Some("no")),
            other => panic!("expected PermissionDenied, got {other:?}"),
        }
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    enum ServerAnswer {
        Permissions(PermissionQuery),
        Stats(Box<tcp::UserStats>),
        Bans(BanList),
        Rules(tcp::Acl),
        Names(tcp::QueryUsers),
        Users(UserList),
        Denied(PermissionDenied),
    }

    /// Runs a connection against a server that sends `sync`, reads one message per command in `commands`, sends
    /// `answers`, and hangs up. Returns what the server read and the events the UI got.
    async fn exchange(
        sync: mumble_client::mumble_proto::tcp::ServerSync,
        commands: Vec<ConnectionCommand>,
        answers: Vec<ServerAnswer>,
    ) -> (Vec<Message>, Vec<NetEvent>) {
        exchange_and_follow_up(sync, commands, answers, 0).await
    }

    /// Like [`exchange`], but the server waits for `followed_up` more messages after its answers.
    async fn exchange_and_follow_up(
        sync: mumble_client::mumble_proto::tcp::ServerSync,
        commands: Vec<ConnectionCommand>,
        answers: Vec<ServerAnswer>,
        followed_up: usize,
    ) -> (Vec<Message>, Vec<NetEvent>) {
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let expected = commands.len();
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            let mut read = Vec::new();
            for _ in 0..expected {
                read.push(mumble_client::message::read_message(&mut server_io).await.unwrap());
            }
            for answer in answers {
                match answer {
                    ServerAnswer::Permissions(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::PermissionQuery, &answer).await.unwrap();
                    }
                    ServerAnswer::Stats(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::UserStats, &*answer).await.unwrap();
                    }
                    ServerAnswer::Bans(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::BanList, &answer).await.unwrap();
                    }
                    ServerAnswer::Rules(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::Acl, &answer).await.unwrap();
                    }
                    ServerAnswer::Names(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::QueryUsers, &answer).await.unwrap();
                    }
                    ServerAnswer::Users(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::UserList, &answer).await.unwrap();
                    }
                    ServerAnswer::Denied(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::PermissionDenied, &answer).await.unwrap();
                    }
                }
            }
            for _ in 0..followed_up {
                read.push(mumble_client::message::read_message(&mut server_io).await.unwrap());
            }
            read
        });

        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        for command in commands {
            commands_tx.send(command).await.unwrap();
        }
        let local = Carried {
            options: VoiceOptions { aec_enabled: false, ..Default::default() },
            self_audio: SelfAudioState::default(),
            transport: TransportStart::default(),
            auto_reconnect: false,
            ..Carried::test()
        };
        let audio = AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() };
        drive_connection(connection, outcome, &events_tx, commands_rx, None, local, audio).await;
        drop(events_tx);
        let mut events = Vec::new();
        while let Ok(event) = events_rx.recv().await {
            events.push(event);
        }
        (server.await.unwrap(), events)
    }

    #[tokio::test]
    async fn my_avatar_comment_and_registration_are_sent_about_myself() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let commands = vec![ConnectionCommand::SetMyAvatar(vec![1, 2]), ConnectionCommand::SetMyAvatar(Vec::new()), ConnectionCommand::SetMyComment("<b>hi</b>".into()), ConnectionCommand::RegisterMyself];
        let (read, _) = exchange(sync, commands, Vec::new()).await;
        let about_me = |state| Message::UserState(UserState { session: Some(7), ..state });
        assert_eq!(
            read,
            [
                about_me(UserState { texture: Some(vec![1, 2]), ..Default::default() }),
                about_me(UserState { texture: Some(Vec::new()), ..Default::default() }),
                about_me(UserState { comment: Some("<b>hi</b>".into()), ..Default::default() }),
                about_me(UserState { user_id: Some(0), ..Default::default() }),
            ]
        );
    }

    #[tokio::test]
    async fn a_password_joins_the_present_rules() {
        let sync = || tcp::ServerSync { session: Some(7), ..Default::default() };
        let set = || ConnectionCommand::ChangeAccessRules { channel_id: 3, change: RulesChange::Password(Token::new("word")) };
        let present = || {
            let friends = tcp::acl::ChanAcl { group: Some("friends".into()), inherited: Some(false), ..Default::default() };
            tcp::Acl { channel_id: 3, acls: vec![friends], ..Default::default() }
        };
        let (read, events) = exchange_and_follow_up(sync(), vec![set()], vec![ServerAnswer::Rules(present())], 2).await;
        let [Message::Acl(question), Message::Acl(change), Message::Acl(again)] = read.as_slice() else { panic!("{read:?}") };
        assert!(question.query() && question.acls.is_empty() && again == question);
        assert!(!change.query() && change.acls.len() == 3 && change.acls[0].group() == "friends");
        assert!(!events.iter().any(|event| matches!(event, NetEvent::AccessRules(_))), "the server has not said what it made of it");

        // Refused: the password must not join rules that arrive later.
        let denied = PermissionDenied { permission: Some(Permissions::WRITE.bits()), ..Default::default() };
        let (read, events) = exchange(sync(), vec![set()], vec![ServerAnswer::Denied(denied), ServerAnswer::Rules(present())]).await;
        assert_eq!(read.len(), 1);
        assert!(events.contains(&NetEvent::AccessRules(RulesAnswer::Present(present().into()))));
    }

    #[tokio::test]
    async fn a_registered_user_is_found_by_name() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let answer = tcp::QueryUsers { ids: vec![12], names: vec!["Bob".into()] };
        let (read, events) = exchange(sync, vec![ConnectionCommand::FindRegisteredUser("bob".into())], vec![ServerAnswer::Names(answer)]).await;
        assert_eq!(read, [Message::QueryUsers(tcp::QueryUsers { ids: Vec::new(), names: vec!["bob".into()] })]);
        assert!(events.contains(&NetEvent::RegisteredNames(vec![(12, "Bob".into())])));
    }

    #[tokio::test]
    async fn a_ban_joins_the_present_list_and_then_kicks() {
        let sync = || tcp::ServerSync { session: Some(7), ..Default::default() };
        let ban = || {
            let start = chrono::DateTime::UNIX_EPOCH;
            let ban = NewBan { address: None, certificate: Some("ab".into()), name: "bob".into(), reason: "spam".into(), start, duration: None };
            ConnectionCommand::ChangeBans(BanChange::Add { ban: ban.into(), kick: Some(4) })
        };
        let present = tcp::ban_list::BanEntry { hash: Some("cd".into()), ..Default::default() };
        let answers = vec![ServerAnswer::Bans(BanList { bans: vec![present.clone()], query: None })];
        let (read, _) = exchange_and_follow_up(sync(), vec![ban()], answers, 3).await;
        let [Message::BanList(question), Message::BanList(list), Message::UserRemove(kick), Message::BanList(again)] = read.as_slice() else { panic!("{read:?}") };
        assert!(question.query() && question.bans.is_empty() && again == question);
        assert!(!list.query() && list.bans.len() == 2 && list.bans[0] == present);
        assert_eq!((kick.session, kick.reason(), kick.ban()), (4, "spam", false));

        // Refused: the ban must not join a list that arrives later.
        let denied = PermissionDenied { permission: Some(Permissions::BAN.bits()), ..Default::default() };
        let answers = vec![ServerAnswer::Denied(denied), ServerAnswer::Bans(BanList::default()), ServerAnswer::Permissions(PermissionQuery::default())];
        let (read, events) = exchange(sync(), vec![ban()], answers).await;
        assert_eq!(read.len(), 1);
        assert!(events.contains(&NetEvent::BanList(Vec::new())));
    }

    #[tokio::test]
    async fn registered_users_are_asked_for_again_after_a_change() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let amy = tcp::user_list::User { user_id: 3, name: Some("amy".into()), ..Default::default() };
        let answers = vec![ServerAnswer::Users(UserList { users: vec![amy] })];
        let commands = vec![ConnectionCommand::ChangeRegistration(RegistrationChange::Remove(vec![4]))];
        let (client_reads, events) = exchange_and_follow_up(sync, commands, answers, 1).await;
        let [Message::UserList(change), Message::UserList(question)] = client_reads.as_slice() else { panic!("{client_reads:?}") };
        assert!(change.users.len() == 1 && question.users.is_empty());
        let amy = RegisteredUser { id: 3, name: "amy".into(), last_seen: None, last_channel: None };
        assert!(events.contains(&NetEvent::RegisteredUsers(vec![amy])));
    }

    #[tokio::test]
    async fn others_are_registered_and_lose_their_content() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let commands = vec![
            ConnectionCommand::RegisterUser(4),
            ConnectionCommand::RemoveContent { session: 4, content: UserContent::Comment },
            ConnectionCommand::RemoveContent { session: 4, content: UserContent::Avatar },
        ];
        let (read, _) = exchange(sync, commands, Vec::new()).await;
        let about = |state: UserState| Message::UserState(UserState { session: Some(4), ..state });
        assert_eq!(
            read,
            [
                about(UserState { user_id: Some(0), ..Default::default() }),
                about(UserState { comment: Some(String::new()), ..Default::default() }),
                about(UserState { texture: Some(Vec::new()), ..Default::default() }),
            ]
        );
    }

    #[tokio::test]
    async fn channels_are_added_edited_linked_and_removed() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let new = NewChannel { parent: 1, name: "Hall".into(), description: String::new(), position: -1, max_users: 0, temporary: true };
        let edit = ChannelEdit { parent: Some(2), position: Some(3), ..Default::default() };
        let commands = vec![
            ConnectionCommand::AddChannel(new),
            ConnectionCommand::EditChannel { channel_id: 5, edit },
            ConnectionCommand::LinkChannels { channel_id: 5, other: 1 },
            ConnectionCommand::UnlinkChannels { channel_id: 5, others: vec![1, 2] },
            ConnectionCommand::RemoveChannel(5),
        ];
        let (read, _) = exchange(sync, commands, Vec::new()).await;
        assert_eq!(
            read,
            [
                Message::ChannelState(ChannelState {
                    parent: Some(1),
                    name: Some("Hall".into()),
                    description: Some(String::new()),
                    position: Some(-1),
                    max_users: Some(0),
                    temporary: Some(true),
                    ..Default::default()
                }),
                Message::ChannelState(ChannelState { channel_id: Some(5), parent: Some(2), position: Some(3), ..Default::default() }),
                Message::ChannelState(ChannelState { channel_id: Some(5), links_add: vec![1], ..Default::default() }),
                Message::ChannelState(ChannelState { channel_id: Some(5), links_remove: vec![1, 2], ..Default::default() }),
                Message::ChannelRemove(ChannelRemove { channel_id: 5 }),
            ]
        );
    }

    #[tokio::test]
    async fn content_and_statistics_are_asked_for_and_the_statistics_reach_the_ui() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let commands = vec![
            ConnectionCommand::RequestContent(ContentRequest::Avatars(vec![1, 2])),
            ConnectionCommand::RequestContent(ContentRequest::Comment(1)),
            ConnectionCommand::RequestContent(ContentRequest::Description(5)),
            ConnectionCommand::RequestUserStats { session: 1, scope: StatsScope::Everything },
            ConnectionCommand::RequestUserStats { session: 1, scope: StatsScope::Counters },
        ];
        // The second answer names nobody and is dropped.
        let answers = vec![
            ServerAnswer::Stats(Box::new(tcp::UserStats { session: Some(1), onlinesecs: Some(3), ..Default::default() })),
            ServerAnswer::Stats(Box::default()),
        ];
        let (read, events) = exchange(sync, commands, answers).await;
        match &read[..] {
            [Message::RequestBlob(avatars), Message::RequestBlob(comment), Message::RequestBlob(description), Message::UserStats(full), Message::UserStats(counters)] => {
                assert_eq!(*avatars, RequestBlob { session_texture: vec![1, 2], ..Default::default() });
                assert_eq!(*comment, RequestBlob { session_comment: vec![1], ..Default::default() });
                assert_eq!(*description, RequestBlob { channel_description: vec![5], ..Default::default() });
                assert_eq!((full.session, full.stats_only()), (Some(1), false));
                assert_eq!((counters.session, counters.stats_only()), (Some(1), true));
            }
            other => panic!("unexpected messages: {other:?}"),
        }
        let answers: Vec<_> = events.iter().filter(|event| matches!(event, NetEvent::UserStats { .. })).collect();
        let stats = UserStats { online: Some(std::time::Duration::from_secs(3)), ..Default::default() };
        assert_eq!(answers, [&NetEvent::UserStats { session: 1, stats: Box::new(stats) }]);
    }

    #[tokio::test]
    async fn permissions_are_asked_for_and_the_answers_reach_the_ui() {
        let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), permissions: Some(0x1_0004), ..Default::default() };
        let answers = vec![
            ServerAnswer::Permissions(PermissionQuery { channel_id: Some(3), permissions: Some(0x4), flush: None }),
            ServerAnswer::Permissions(PermissionQuery { channel_id: Some(3), permissions: Some(0x204), flush: Some(true) }),
            ServerAnswer::Permissions(PermissionQuery { channel_id: Some(4), permissions: None, flush: None }),
        ];
        let (read, events) = exchange(sync, vec![ConnectionCommand::QueryPermissions(3)], answers).await;
        match &read[..] {
            [Message::PermissionQuery(query)] => assert_eq!((query.channel_id, query.permissions, query.flush), (Some(3), None, None)),
            other => panic!("expected one PermissionQuery, got {other:?}"),
        }
        let granted = |channel_id, permissions| NetEvent::PermissionsGranted { channel_id, permissions };
        assert_eq!(
            events,
            vec![
                NetEvent::ServerConnected { session: 7 },
                granted(0, Permissions::KICK | Permissions::ENTER),
                NetEvent::InitialSyncComplete,
                granted(3, Permissions::ENTER),
                NetEvent::PermissionsDropped,
                granted(3, Permissions::ENTER | Permissions::TEXT_MESSAGE),
                disconnected(DisconnectCause::Lost(None)),
            ]
        );
    }

    /// A server that sends `channels` and `me` during the handshake; then `after`, and hangs up. Returns what the
    /// client sent after the handshake, how the connection ended, and what it left for the next one.
    async fn return_to(last: LastChannel, me: UserState, after: Option<UserRemove>) -> (Vec<Message>, DisconnectCause, Carried) {
        connect_again(Carried { channel: Some(last), ..Carried::test() }, me, after, Vec::new()).await
    }

    /// [`return_to`] with everything the last connection left, and with `commands` of the user.
    async fn connect_again(
        mut carried: Carried,
        me: UserState,
        after: Option<UserRemove>,
        commands: Vec<ConnectionCommand>,
    ) -> (Vec<Message>, DisconnectCause, Carried) {
        use mumble_client::mumble_proto::tcp::ServerSync;
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            for (id, name, can_enter) in [(0, "Root", true), (3, "Lounge", true), (4, "Staff", false)] {
                let channel = ChannelState { channel_id: Some(id), name: Some(name.into()), can_enter: Some(can_enter), ..Default::default() };
                mumble_client::message::write_message(&mut server_io, MessageType::ChannelState, &channel).await.unwrap();
            }
            mumble_client::message::write_message(&mut server_io, MessageType::UserState, &me).await.unwrap();
            let sync = ServerSync { session: Some(7), ..Default::default() };
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            if let Some(remove) = after {
                mumble_client::message::write_message(&mut server_io, MessageType::UserRemove, &remove).await.unwrap();
            }
            let read = tokio::time::timeout(std::time::Duration::from_millis(200), mumble_client::message::read_message(&mut server_io)).await;
            read.into_iter().map(Result::unwrap).collect::<Vec<_>>()
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, _events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = test_connection_commands();
        for command in commands {
            commands_tx.try_send(command).unwrap();
        }
        let cause = super::drive_connection(connection, outcome, &events_tx, commands_rx, None, &mut carried, no_audio()).await;
        (server.await.unwrap(), cause, carried)
    }

    fn channel(id: u32, name: &str) -> LastChannel {
        LastChannel { id, name: name.into() }
    }

    #[tokio::test]
    async fn a_new_connection_goes_back_to_the_last_channel_if_it_can() {
        let me = UserState { session: Some(7), name: Some("me".into()), channel_id: Some(0), ..Default::default() };
        let (sent, cause, carried) = return_to(channel(3, "Lounge"), me.clone(), None).await;
        match &sent[..] {
            [Message::UserState(state)] => assert_eq!((state.session, state.channel_id), (Some(7), Some(3))),
            other => panic!("expected one move, got {other:?}"),
        }
        assert_eq!(cause, DisconnectCause::Lost(None));
        assert_eq!(carried.channel, Some(channel(0, "Root")), "the server never confirmed the move");

        let there = UserState { channel_id: Some(3), ..me.clone() };
        let (sent, _, carried) = return_to(channel(3, "Lounge"), there, None).await;
        assert!(sent.is_empty(), "already there: {sent:?}");
        assert_eq!(carried.channel, Some(channel(3, "Lounge")));

        for last in [channel(4, "Staff"), channel(3, "Renamed"), channel(9, "Gone")] {
            let (sent, _, _) = return_to(last.clone(), me.clone(), None).await;
            assert!(sent.is_empty(), "{last:?}: {sent:?}");
        }
    }

    #[tokio::test]
    async fn listened_channels_and_their_volume_reach_the_server() {
        let me = UserState { session: Some(7), name: Some("me".into()), channel_id: Some(0), listening_channel_add: vec![4], ..Default::default() };
        let listened = vec![ListenedChannel { channel: channel(3, "Lounge"), volume: 0.5 }];
        let (sent, _, carried) = connect_again(Carried { listened, ..Carried::test() }, me.clone(), None, Vec::new()).await;
        match &sent[..] {
            [Message::UserState(state)] => {
                assert_eq!((state.session, &state.listening_channel_add[..]), (Some(7), &[3][..]));
                assert_eq!(state.listening_volume_adjustment, [listening_volume(3, 0.5)]);
            }
            other => panic!("expected one request, got {other:?}"),
        }
        assert_eq!(carried.listened, [ListenedChannel { channel: channel(4, "Staff"), volume: 1.0 }], "what the server confirmed");

        let command = ConnectionCommand::SetListeningVolume { channel_id: 4, volume: 0.25 };
        let (sent, _, _) = connect_again(Carried::test(), me, None, vec![command]).await;
        match &sent[..] {
            [Message::UserState(state)] => {
                assert_eq!((state.session, &state.listening_volume_adjustment[..]), (Some(7), &[listening_volume(4, 0.25)][..]));
            }
            other => panic!("expected the volume, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tokens_change_and_the_connection_is_described_while_it_runs() {
        use mumble_client::mumble_proto::tcp::ServerSync;
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            let sync = ServerSync { session: Some(7), max_bandwidth: Some(72_000), ..Default::default() };
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            let message = mumble_client::message::read_message(&mut server_io).await.unwrap();
            (message, server_io)
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, _events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = test_connection_commands();
        let tokens = AccessTokens::from_lines("staff\nmusic");
        let (answer, answers) = async_channel::unbounded();
        commands_tx.try_send(ConnectionCommand::DescribeConnection(answer)).unwrap();
        commands_tx.try_send(ConnectionCommand::SetAccessTokens(tokens.clone())).unwrap();
        let mut carried = Carried::test();
        let running = super::drive_connection(connection, outcome, &events_tx, commands_rx, None, &mut carried, no_audio());
        let (_, report) = tokio::join!(running, async {
            let report = answers.recv().await.unwrap();
            let (message, _hang_up) = server.await.unwrap();
            let Message::Authenticate(sent) = message else { panic!("expected the tokens, got {message:?}") };
            assert_eq!((sent.tokens.len(), sent.tokens[0].as_str(), sent.username.as_deref()), (2, "staff", None));
            report
        });
        assert_eq!((report.max_bandwidth, report.voice_bandwidth, report.transport), (Some(72_000), None, None));
        assert_eq!(carried.tokens, tokens, "the next connection logs in with them");
    }

    #[tokio::test]
    async fn a_kick_is_told_from_a_lost_connection() {
        let me = UserState { session: Some(7), channel_id: Some(0), ..Default::default() };
        for (session, ban, expected) in [
            (7, Some(false), DisconnectCause::Removed { ban: false }),
            (7, Some(true), DisconnectCause::Removed { ban: true }),
            (8, Some(true), DisconnectCause::Lost(None)),
        ] {
            let kick = UserRemove { session, ban, ..Default::default() };
            let (_, cause, _) = return_to(channel(0, "Root"), me.clone(), Some(kick)).await;
            assert_eq!(cause, expected);
        }
    }

    /// B1 of WP-R04: a mute can be lifted, and only what silences the user is sent.
    #[tokio::test]
    async fn lifting_a_mute_sends_only_what_silences_the_user() {
        let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() };
        let lift = |mute, suppress| ConnectionCommand::SetUserMute { session: 9, change: MuteChange::Lift { mute, suppress } };
        let (read, _) = exchange(sync, vec![lift(true, false), lift(false, true), lift(true, true)], Vec::new()).await;
        let sent: Vec<_> = read
            .into_iter()
            .map(|message| match message {
                Message::UserState(state) => (state.session, state.mute, state.suppress),
                other => panic!("expected UserState, got {other:?}"),
            })
            .collect();
        assert_eq!(sent, vec![(Some(9), Some(false), None), (Some(9), None, Some(false)), (Some(9), Some(false), Some(false))]);
    }

    #[tokio::test]
    async fn connection_command_move_to_channel_is_sent_as_a_user_state_delta() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            // The next message the client writes should be the UserState delta `MoveToChannel` produces.
            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(7));
                    assert_eq!(user_state.channel_id, Some(12));
                    assert_eq!(user_state.self_mute, None);
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io); // ends the client's `next_event` loop with a clean EOF
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::MoveToChannel(12)).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// Review M9: a self-muted (or deafened) user's state reaches the server right after `ServerSync`,
    /// from the network thread itself, before any UI round trip.
    #[tokio::test]
    async fn the_initial_self_audio_state_is_sent_before_the_roster_burst() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(7));
                    assert_eq!(user_state.self_mute, Some(true), "deafened implies muted");
                    assert_eq!(user_state.self_deaf, Some(true));
                }
                other => panic!("expected UserState, got {other:?}"),
            }
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, _events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = async_channel::unbounded();
        let self_audio = SelfAudioState { mute: false, deaf: true };
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { self_audio, auto_reconnect: false, ..Carried::test() }, no_audio()).await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn connection_command_send_text_message_is_sent_as_a_text_message() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::TextMessage(text_message) => {
                    assert_eq!(text_message.channel_id, vec![3]);
                    assert_eq!(text_message.message, "<b>hi</b>");
                }
                other => panic!("expected TextMessage, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::SendTextMessage { channel_id: 3, html: "<b>hi</b>".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::KickUser` is sent as a `UserRemove` with `ban: Some(false)`.
    #[tokio::test]
    async fn connection_command_kick_user_is_sent_as_a_user_remove_with_ban_false() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserRemove(user_remove) => {
                    assert_eq!(user_remove.session, 9);
                    assert_eq!(user_remove.reason.as_deref(), Some("spamming"));
                    assert_eq!(user_remove.ban, Some(false));
                }
                other => panic!("expected UserRemove, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::KickUser { session: 9, reason: "spamming".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::MoveUserToChannel` targets the given `session`, distinct from
    /// `MoveToChannel` (which always targets `my_session`).
    #[tokio::test]
    async fn connection_command_move_user_to_channel_targets_the_given_session() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(9));
                    assert_eq!(user_state.channel_id, Some(0));
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::MoveUserToChannel { session: 9, channel_id: 0 }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::BanUser` is the same wire shape as `KickUser` with `ban: Some(true)`.
    #[tokio::test]
    async fn connection_command_ban_user_is_sent_as_a_user_remove_with_ban_true() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserRemove(user_remove) => {
                    assert_eq!(user_remove.session, 9);
                    assert_eq!(user_remove.ban, Some(true));
                }
                other => panic!("expected UserRemove, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::BanUser { session: 9, reason: "abuse".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::SetUserMute` targets the given `session`, never `my_session` —
    /// the distinction from `SetSelfMute` that makes this an admin action on someone else.
    #[tokio::test]
    async fn connection_command_set_user_mute_targets_the_given_session_not_my_session() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(9));
                    assert_eq!(user_state.mute, Some(true));
                    assert_eq!(user_state.self_mute, None);
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::SetUserMute { session: 9, change: MuteChange::Mute }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::ToggleChannelListening` always targets the local user's own
    /// session (`my_session`) — "I am now listening," never something done to another user.
    #[tokio::test]
    async fn connection_command_toggle_channel_listening_targets_my_session() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(7));
                    assert_eq!(user_state.listening_channel_add, vec![12]);
                    assert!(user_state.listening_channel_remove.is_empty());
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::ToggleChannelListening { channel_id: 12, listening: true }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::SendPrivateMessage` populates `TextMessage.session`, never
    /// `channel_id` — the wire-level distinction between a private message and a channel one.
    #[tokio::test]
    async fn connection_command_send_private_message_targets_sessions_not_a_channel() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::TextMessage(text_message) => {
                    assert_eq!(text_message.session, vec![9]);
                    assert!(text_message.channel_id.is_empty());
                    assert_eq!(text_message.message, "hi there");
                }
                other => panic!("expected TextMessage, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::SendPrivateMessage { sessions: vec![9], html: "hi there".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::SendChannelMessage { recursive: true, .. }` populates `tree_id`
    /// instead of `channel_id` — the wire-level "also send to sub-channels" flag.
    #[tokio::test]
    async fn connection_command_send_channel_message_recursive_sets_tree_id() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::TextMessage(text_message) => {
                    assert_eq!(text_message.tree_id, vec![3]);
                    assert!(text_message.channel_id.is_empty());
                }
                other => panic!("expected TextMessage, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx
            .send(ConnectionCommand::SendChannelMessage { channel_id: 3, html: "hi all".into(), recursive: true })
            .await
            .unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 7.1: `ConnectionCommand::UpdateVoiceOptions` reaching a connection that actually has a live
    /// `VoicePath` (unlike every other test above, which passes `voice_setup: None`) must not error or
    /// hang the connection — proves the wiring in `drive_connection`'s `connection_commands` arm
    /// actually calls `VoicePath::update_options` instead of, say, mismatching a type and failing to
    /// compile only for the `None` path tests to hide it. `VoicePath::update_options`'s own effect on
    /// `TransmitMode`/DSP config is unit-tested directly in `net::voice`.
    #[tokio::test]
    async fn connection_command_update_voice_options_does_not_disrupt_a_live_voice_path() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::CryptSetup,
                &mumble_client::mumble_proto::tcp::CryptSetup {
                    key: Some(vec![1u8; 16]),
                    client_nonce: Some(vec![2u8; 16]),
                    server_nonce: Some(vec![3u8; 16]),
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx
            .send(ConnectionCommand::UpdateVoiceOptions(VoiceOptions { transmit_mode: TransmitMode::Continuous, ..Default::default() }))
            .await
            .unwrap();

        let voice_setup = VoiceSetup { peer: "127.0.0.1:0".parse().unwrap() };
        drive_connection(connection, outcome, &events_tx, commands_rx, Some(voice_setup), Carried { options: VoiceOptions { transmit_mode: TransmitMode::Ptt, aec_enabled: false, ..Default::default() }, auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        // WP-R02 part 2: the voice path reports the transport it starts on.
        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::VoiceTransportChanged { server: String::new(), state: VoiceTransportState::Udp { confirmed: false }, transition: None }
        );
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// While the interface does nothing, the server is held back and the connection stays up, however long it takes.
    #[tokio::test(start_paused = true)]
    async fn a_busy_interface_holds_the_server_back_and_loses_nothing() {
        const SENT: u32 = 2_000;
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() };
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            let (mut from_client, mut to_client) = tokio::io::split(server_io);
            let read = tokio::spawn(async move {
                let mut pings = 0;
                while let Ok(frame) = mumble_client::tcp::read_frame(&mut from_client).await {
                    pings += u32::from(frame.type_id == MessageType::Ping as u16);
                }
                pings
            });
            for id in 0..SENT {
                let user = UserState { session: Some(100 + id), ..Default::default() };
                mumble_client::message::write_message(&mut to_client, MessageType::UserState, &user).await.unwrap();
            }
            tokio::io::AsyncWriteExt::shutdown(&mut to_client).await.unwrap();
            read.await.unwrap()
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events) = async_channel::unbounded();
        let (_commands, commands_rx) = test_connection_commands();
        let interface = async {
            tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            assert_eq!(events.len(), MAX_WAITING_EVENTS);
            let mut users = 0;
            while !matches!(events.recv().await.unwrap(), NetEvent::ServerDisconnected { .. }) {
                users += 1;
                assert!(events.len() <= MAX_WAITING_EVENTS);
            }
            users - 2 // `ServerConnected` and `InitialSyncComplete`
        };
        let connected = drive_connection(connection, outcome, &events_tx, commands_rx, None, test_carried(), no_audio());
        let ((), users) = tokio::join!(connected, interface);
        assert_eq!(users, SENT);
        let pings = server.await.unwrap();
        assert!(pings >= 23, "one every 5 s of the 120 s: {pings}");
    }
}
