//! The voice of a running connection.

use mumble_client::connection::Connection;
use mumble_client::mumble_proto::tcp::{UserState, VoiceTarget};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant as ClockInstant;

use crate::audio::levels::VoiceLevels;
use crate::net::connection_report::Latency;
use crate::net::event::NetEvent;
use crate::net::voice::{self, Destination, Transport, TransportTransition, VoiceOptions, VoicePath, VoiceTransportState};
use crate::net::voice_targets::{Audience, VoiceTargets};

/// Where the voice for `audience` goes, and what the server must be told first.
pub(super) fn destination_for(audience: Option<Audience>, targets: &mut VoiceTargets) -> (Destination, Option<VoiceTarget>) {
    match audience {
        None => (Destination::Channel, None),
        Some(audience) if audience.is_empty() => (Destination::Nobody, None),
        Some(audience) => {
            let (number, message) = targets.number_for(&audience);
            (Destination::Audience { number, heard_as: audience.heard_as() }, message)
        }
    }
}

/// Keeps who is a priority speaker, for whom the others are lowered.
pub(super) fn note_priority(levels: &mut VoiceLevels, user_state: &UserState) {
    if let (Some(session), Some(priority)) = (user_state.session, user_state.priority_speaker) {
        levels.set_priority(session, priority);
    }
}

/// Tells once that the server's limit lowers the quality the user chose: `reported` is the last limit and bitrate told.
pub(super) async fn report_voice_limit(
    options: &VoiceOptions,
    limit: Option<u32>,
    reported: &mut Option<(u32, u32)>,
    events: &async_channel::Sender<NetEvent>,
) {
    let limited = options.within_bandwidth(limit);
    let bitrate = limited.effective_bitrate_and_frame_ms().0.unsigned_abs();
    let now = limit.filter(|_| limited != *options).map(|limit| (limit, bitrate));
    if let Some((limit, bitrate)) = now.filter(|_| now != *reported) {
        let _ = events.send(NetEvent::VoiceLimited { limit, bitrate }).await;
    }
    *reported = now;
}

/// Sends `NetEvent::VoiceTransportChanged` for an automatic transition, or when the shown state (the
/// policy's state and its "UDP confirmed" hint, `VoicePath::transport_state`) differs from the last one
/// reported. Nothing at all for a legacy session (`state` is `None`, STEP 9.8).
pub(super) async fn report_transport(
    state: Option<VoiceTransportState>,
    reported: &mut Option<VoiceTransportState>,
    transition: Option<TransportTransition>,
    server: &str,
    events: &async_channel::Sender<NetEvent>,
) {
    let Some(state) = state else {
        return;
    };
    if transition.is_none() && *reported == Some(state) {
        return;
    }
    *reported = Some(state);
    match transition {
        Some(transition) => tracing::info!(?transition, ?state, "voice transport changed"),
        None => tracing::debug!(?state, "voice transport state"),
    }
    let _ = events.send(NetEvent::VoiceTransportChanged { server: server.to_owned(), state, transition }).await;
}

/// Sends one plaintext ping through the TCP tunnel (ADR-0052 D-10: Murmur drops it, but it moves this
/// client's incoming voice to TCP). Nothing is sent on a legacy session, which cannot encode it; a
/// locally refused send is logged and dropped. Only a fatal send error is returned.
pub(super) async fn send_tunnel_ping<S: AsyncRead + AsyncWrite + Unpin>(
    connection: &mut Connection<S>,
    path: &mut VoicePath,
    timestamp: u64,
) -> Result<(), mumble_client::connection::SendError> {
    let payload = match path.encode_tunnel_ping(timestamp) {
        Ok(payload) => payload,
        Err(e) => {
            tracing::debug!("no tunnelled ping: {e}");
            return Ok(());
        }
    };
    match connection.send_udp_tunnel(payload).await {
        Err(e) if e.is_fatal() => Err(e),
        Err(e) => {
            tracing::warn!("tunnelled ping refused locally: {e}");
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Decrypts and dispatches one incoming voice packet (a real UDP datagram, or an unwrapped
/// `Message::UdpTunnel` payload). `path.handle_incoming` already fed any `Audio` event straight into
/// its jitter buffer (rendered by the pump tick, see `drive_connection`'s `voice_pump_timer` arm) —
/// this just logs. Returns whether the caller should now send `voice::build_resync_request()` over the
/// TCP control channel (librumble's `ResyncRule`, inside `handle_incoming`) — left to the caller since
/// only it holds the `Connection` to send on.
pub(super) fn handle_voice_incoming(path: &mut VoicePath, packet: &[u8], transport: Transport, udp_latency: &mut Latency) -> bool {
    let now = ClockInstant::now();
    match path.handle_incoming(packet, transport, now) {
        voice::IncomingOutcome::Audio { sender_session, frame_number, samples, is_terminator } => {
            tracing::debug!(sender_session, frame_number, samples, is_terminator, "voice frame received");
            false
        }
        voice::IncomingOutcome::Ping { timestamp } => {
            tracing::debug!(timestamp, ?transport, "voice ping received");
            // Through the tunnel it would measure TCP.
            if transport == Transport::Udp {
                udp_latency.answered(timestamp, now);
            }
            false
        }
        // `mumble-client`'s `legacy-udp` feature is on by default and not disabled by `rumble`'s
        // dependency declaration, so this variant is always compiled in here.
        voice::IncomingOutcome::UnsupportedLegacyCodec { sender_session, codec } => {
            tracing::debug!(sender_session, ?codec, "unsupported legacy voice codec");
            false
        }
        voice::IncomingOutcome::MalformedTunnelPacket => {
            tracing::debug!("malformed tunnelled voice packet ignored");
            false
        }
        voice::IncomingOutcome::UnknownSender { sender_session } => {
            tracing::debug!(
                sender_session,
                ?transport,
                "voice from a session the server has not announced ignored"
            );
            false
        }
        voice::IncomingOutcome::MalformedUdpPacket => {
            tracing::debug!("undecodable voice datagram ignored");
            false
        }
        voice::IncomingOutcome::DecryptFailed { resend_resync_request } => {
            tracing::warn!(?transport, "voice packet decrypt failed");
            resend_resync_request
        }
    }
}

/// User-visible text of the one-time notice shown when the server only accepts legacy-format voice.
const LEGACY_SERVER_VOICE_NOTICE: &str =
    "This server runs a Mumble version older than 1.5. Rumble cannot send voice to it; you can still hear others and use chat.";

/// Whether `error` means the server needs the legacy voice format, which librumble does not send.
fn is_legacy_voice_refusal(error: &mumble_client::voice::VoiceSessionError) -> bool {
    matches!(error, mumble_client::voice::VoiceSessionError::LegacySendingNotSupported)
}

/// On the first legacy-format refusal: marks outgoing voice as refused for this connection and tells the UI
/// once. Returns whether `error` was such a refusal, so the caller stops encoding frames.
pub(super) async fn refuse_outgoing_voice(
    error: &mumble_client::voice::VoiceSessionError,
    refused: &mut bool,
    events: &async_channel::Sender<NetEvent>,
) -> bool {
    if !is_legacy_voice_refusal(error) {
        return false;
    }
    if !*refused {
        *refused = true;
        tracing::info!("server needs legacy-format voice; outgoing voice disabled for this connection");
        let _ = events.send(NetEvent::VoiceUnavailable { reason: LEGACY_SERVER_VOICE_NOTICE.to_owned() }).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::levels::{HeardAs, OutputVolume};
    use crate::net::command::ConnectionCommand;
    use crate::net::connection::tests::{drive_connection, no_audio, test_carried, test_client_info, test_connection_commands, test_credentials};
    use crate::net::start::{AudioHandles, Carried, HeldKeys, SelfAudioState};
    use crate::net::voice::{FallbackReason, TransmitMode, TransportStart, VoiceSetup};

    #[test]
    fn only_the_legacy_sending_error_refuses_outgoing_voice() {
        use mumble_client::voice::VoiceSessionError;
        assert!(is_legacy_voice_refusal(&VoiceSessionError::LegacySendingNotSupported));
        assert!(!is_legacy_voice_refusal(&VoiceSessionError::UnrecognizedPacket));
    }

    #[tokio::test]
    async fn a_legacy_refusal_notifies_the_ui_once() {
        use mumble_client::voice::VoiceSessionError;
        let (tx, rx) = async_channel::unbounded();
        let mut refused = false;
        for _ in 0..3 {
            assert!(refuse_outgoing_voice(&VoiceSessionError::LegacySendingNotSupported, &mut refused, &tx).await);
        }
        assert!(refused);
        assert_eq!(rx.len(), 1);
        assert!(matches!(rx.try_recv(), Ok(NetEvent::VoiceUnavailable { .. })));
        assert!(!refuse_outgoing_voice(&VoiceSessionError::UnrecognizedPacket, &mut refused, &tx).await);
    }

    /// STEP 9.9 (WP-R03 D-5), end to end through `drive_connection`: voice plays only from sessions the
    /// server announced. Session 5 comes with the handshake, session 10 with a later `UserState`; session
    /// 9 is never announced; after `UserRemove` of 5, its voice no longer plays. Only announced sessions
    /// produce `TalkingChanged`.
    #[tokio::test]
    async fn drive_connection_plays_voice_only_from_announced_sessions() {
        use mumble_client::codec::{Encoder, Preset};
        use mumble_client::message::write_message;
        use mumble_client::mumble_proto::tcp::{CryptSetup, ServerSync, UserRemove, UserState};
        use mumble_client::mumble_proto::udp::{audio::Header, Audio};
        use mumble_client::tcp::MessageType;
        use tokio::io::DuplexStream;

        async fn announce(io: &mut DuplexStream, session: u32) {
            let user = UserState {
                session: Some(session),
                name: Some(format!("u{session}")),
                ..Default::default()
            };
            write_message(io, MessageType::UserState, &user)
                .await
                .unwrap();
        }
        async fn voice(
            io: &mut DuplexStream,
            encoder: &mut Encoder,
            sender_session: u32,
            frame: u64,
        ) {
            let pcm = vec![1000i16; crate::audio::FRAME_SAMPLES];
            let mut opus = vec![0u8; 960];
            let len = encoder.encode_i16(&pcm, &mut opus).unwrap();
            opus.truncate(len);
            let frame_number = frame * crate::audio::FRAME_NUMBER_STEP;
            let header = Some(Header::Context(0));
            let audio = Audio {
                header,
                sender_session,
                frame_number,
                opus_data: opus,
                ..Default::default()
            };
            let payload = mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Audio(audio));
            mumble_client::tcp::write_frame(io, MessageType::UdpTunnel as u16, &payload)
                .await
                .unwrap();
        }

        let (client_io, mut io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Authenticate
            let key = |byte: u8| Some(vec![byte; 16]);
            let crypt = CryptSetup {
                key: key(1),
                client_nonce: key(2),
                server_nonce: key(3),
            };
            write_message(&mut io, MessageType::CryptSetup, &crypt)
                .await
                .unwrap();
            announce(&mut io, 5).await;
            announce(&mut io, 7).await;
            let sync = ServerSync {
                session: Some(7),
                ..Default::default()
            };
            write_message(&mut io, MessageType::ServerSync, &sync)
                .await
                .unwrap();

            let mut encoder = Encoder::new(
                mumble_client::codec::Channels::Mono,
                crate::audio::SAMPLE_RATE,
                Preset::Voip,
            )
            .unwrap();
            voice(&mut io, &mut encoder, 9, 0).await;
            voice(&mut io, &mut encoder, 5, 0).await;
            announce(&mut io, 10).await;
            voice(&mut io, &mut encoder, 10, 0).await;
            let remove = UserRemove {
                session: 5,
                ..Default::default()
            };
            write_message(&mut io, MessageType::UserRemove, &remove)
                .await
                .unwrap();
            voice(&mut io, &mut encoder, 5, 1).await;
            voice(&mut io, &mut encoder, 9, 1).await;
            // Several 20 ms pump ticks, so the talking changes are drained before the connection ends.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            drop(io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials())
                .await
                .unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        let voice_setup = VoiceSetup {
            peer: "127.0.0.1:9".parse().unwrap(),
        };
        let mut local = test_carried();
        local.options.aec_enabled = false;
        local.transport.force_tcp = true;
        drive_connection(
            connection,
            outcome,
            &events_tx,
            commands_rx,
            Some(voice_setup),
            local,
            no_audio(),
        )
        .await;
        server.await.unwrap();

        let mut talking = Vec::new();
        while let Ok(event) = events_rx.try_recv() {
            if let NetEvent::TalkingChanged {
                session,
                talking: now_talking,
            } = event
            {
                talking.push((session, now_talking));
            }
        }
        let of = |wanted: u32| {
            talking
                .iter()
                .filter(|(session, _)| *session == wanted)
                .map(|(_, t)| *t)
                .collect::<Vec<_>>()
        };
        assert!(of(9).is_empty(), "never announced: {talking:?}");
        assert_eq!(
            of(5),
            vec![Some(HeardAs::Speech), None],
            "plays, stops at its UserRemove, and stays silent after it"
        );
        assert_eq!(
            of(10).first(),
            Some(&Some(HeardAs::Speech)),
            "announced by a later UserState: {talking:?}"
        );
    }

    #[test]
    fn a_held_key_that_reaches_nobody_does_not_fall_back_to_the_channel() {
        let mut targets = VoiceTargets::default();
        assert_eq!(destination_for(None, &mut targets), (Destination::Channel, None));
        assert_eq!(destination_for(Some(Audience::default()), &mut targets), (Destination::Nobody, None));
        let anna = Audience { sessions: [5].into(), ..Default::default() };
        let (destination, message) = destination_for(Some(anna.clone()), &mut targets);
        assert_eq!(destination, Destination::Audience { number: 1, heard_as: HeardAs::Whisper });
        assert!(message.is_some());

        let mut carried = Carried::test();
        carried.remember(&ConnectionCommand::SetAudience(Some(anna)));
        assert!(carried.held.whisper, "the next connection starts silent");
        carried.remember(&ConnectionCommand::SetAudience(None));
        assert!(!carried.held.whisper);
    }

    // ---------------------------------------------------------------------------------------------
    // WP-R02 part 2: the voice transport policy wired into `drive_connection` (paused clock)
    // ---------------------------------------------------------------------------------------------

    /// One scripted connection for the transport tests: a Murmur stand-in on a duplex TCP stream and a
    /// loopback UDP socket, driven on tokio's paused clock (the 5 s keep-alive ticks take no real time).
    struct TransportRig {
        /// Whether the server counts and echoes our UDP datagrams at this time since the start (it always
        /// reads them, to record what arrived).
        udp_works: fn(std::time::Duration) -> bool,
        /// When the server hangs up (and the test ends).
        end: std::time::Duration,
        force_tcp: bool,
        udp_known_broken: bool,
        /// A server older than 1.5 (legacy voice format).
        legacy_server: bool,
        /// When 100 ms of speech is captured (Continuous transmission).
        speech_at: Vec<std::time::Duration>,
        transmit_mode: TransmitMode,
        held: HeldKeys,
        echo_test: bool,
        commands: Vec<(std::time::Duration, ConnectionCommand)>,
    }

    impl Default for TransportRig {
        fn default() -> Self {
            Self {
                udp_works: |_| true,
                end: std::time::Duration::from_secs(60),
                force_tcp: false,
                udp_known_broken: false,
                legacy_server: false,
                speech_at: Vec::new(),
                transmit_mode: TransmitMode::Continuous,
                held: HeldKeys::default(),
                echo_test: false,
                commands: Vec::new(),
            }
        }
    }

    /// What the server saw and the client reported, in milliseconds since the start.
    #[derive(Debug, Default)]
    struct TransportSeen {
        tcp_pings: Vec<u64>,
        udp_datagrams: Vec<u64>,
        udp_pings: Vec<u64>,
        udp_audio: Vec<u64>,
        tunnel_pings: Vec<u64>,
        tunnel_audio: Vec<u64>,
        transport_events: Vec<(u64, VoiceTransportState, Option<TransportTransition>)>,
    }

    impl TransportSeen {
        fn count_between(times: &[u64], from_ms: u64, to_ms: u64) -> usize {
            times.iter().filter(|&&t| (from_ms..to_ms).contains(&t)).count()
        }
    }

    const RIG_KEY: [u8; 16] = [1; 16];

    const RIG_CLIENT_NONCE: [u8; 16] = [2; 16];

    const RIG_SERVER_NONCE: [u8; 16] = [3; 16];

    async fn run_transport_rig(rig: TransportRig) -> TransportSeen {
        use mumble_client::udp::{self as wire, UdpMessage};
        let start = ClockInstant::now();
        let ms = move || start.elapsed().as_millis() as u64;
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let (mut server_read, mut server_write) = tokio::io::split(server_io);

        // The server's UDP side is a plain non-blocking std socket, drained on every server wake-up, so
        // what arrived is read at the virtual instant it was sent.
        let server_udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        server_udp.set_nonblocking(true).unwrap();
        let server_addr = server_udp.local_addr().unwrap();
        let legacy_server = rig.legacy_server;

        let server = tokio::spawn(async move {
            use mumble_client::tcp::MessageType;
            mumble_client::tcp::read_frame(&mut server_read).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_read).await.unwrap(); // Authenticate
            if legacy_server {
                let version = mumble_client::mumble_proto::tcp::Version { version_v1: Some(0x0001_0400), ..Default::default() };
                mumble_client::message::write_message(&mut server_write, MessageType::Version, &version).await.unwrap();
            }
            let crypt_setup = mumble_client::mumble_proto::tcp::CryptSetup {
                key: Some(RIG_KEY.to_vec()),
                client_nonce: Some(RIG_CLIENT_NONCE.to_vec()),
                server_nonce: Some(RIG_SERVER_NONCE.to_vec()),
            };
            mumble_client::message::write_message(&mut server_write, MessageType::CryptSetup, &crypt_setup).await.unwrap();
            let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() };
            mumble_client::message::write_message(&mut server_write, MessageType::ServerSync, &sync).await.unwrap();

            // Frames are read on their own task: `read_frame` is not cancel-safe inside `select!`.
            let (frames_tx, frames_rx) = async_channel::unbounded();
            tokio::spawn(async move {
                while let Ok(frame) = mumble_client::tcp::read_frame(&mut server_read).await {
                    if frames_tx.send(frame).await.is_err() {
                        break;
                    }
                }
            });

            let mut crypt = mumble_client::voice_crypto::VoiceCryptState::new(&RIG_KEY, RIG_SERVER_NONCE, RIG_CLIENT_NONCE);
            let mut good = 0u32;
            let mut seen = TransportSeen::default();
            let mut poll = tokio::time::interval(std::time::Duration::from_millis(10));
            let mut datagram = [0u8; 2048];
            loop {
                let frame = tokio::select! {
                    frame = frames_rx.recv() => frame.ok(),
                    _ = poll.tick() => None,
                };
                let now = ms();
                // UDP first: the client sends a tick's UDP ping just before its TCP ping.
                while let Ok((len, client)) = server_udp.recv_from(&mut datagram) {
                    seen.udp_datagrams.push(now);
                    let Ok(plain) = crypt.decrypt(&datagram[..len]) else { continue };
                    if !(rig.udp_works)(start.elapsed()) {
                        continue;
                    }
                    good += 1;
                    match wire::decode(&plain) {
                        Ok(UdpMessage::Ping(_)) => {
                            seen.udp_pings.push(now);
                            let echo = crypt.encrypt(&plain).unwrap();
                            let _ = server_udp.send_to(&echo, client);
                        }
                        Ok(UdpMessage::Audio(_)) => seen.udp_audio.push(now),
                        Err(_) => {}
                    }
                }
                if let Some(frame) = frame {
                    if frame.type_id == MessageType::Ping as u16 {
                        seen.tcp_pings.push(now);
                        let pong = mumble_client::mumble_proto::tcp::Ping { good: Some(good), ..Default::default() };
                        if mumble_client::message::write_message(&mut server_write, MessageType::Ping, &pong).await.is_err() {
                            break;
                        }
                    } else if frame.type_id == MessageType::UdpTunnel as u16 {
                        match wire::decode(&frame.payload) {
                            Ok(UdpMessage::Ping(_)) => seen.tunnel_pings.push(now),
                            Ok(UdpMessage::Audio(_)) => seen.tunnel_audio.push(now),
                            Err(_) => {}
                        }
                    }
                }
                if start.elapsed() >= rig.end {
                    break;
                }
            }
            drop(server_write);
            seen
        });

        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = test_connection_commands();
        let (mut capture, capture_rx) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 64);
        let (playback, _playback_rx) = rtrb::RingBuffer::<f32>::new(crate::audio::FRAME_SAMPLES * 8);
        let endpoints = crate::audio::VoiceEndpoints { playback, playback_channels: 1, capture: capture_rx, capture_channels: 1, echo_test: rig.echo_test };
        let audio = AudioHandles {
            endpoints: Some(std::sync::Arc::new(std::sync::Mutex::new(endpoints))),
            level_stats: std::sync::Arc::default(),
            output: OutputVolume::default(),
        };
        let local = Carried {
            options: VoiceOptions { transmit_mode: rig.transmit_mode, aec_enabled: false, ..Default::default() },
            held: rig.held,
            self_audio: SelfAudioState::default(),
            transport: TransportStart { server: "rig:64738".into(), force_tcp: rig.force_tcp, udp_known_broken: rig.udp_known_broken },
            auto_reconnect: false,
            ..Carried::test()
        };

        let collector = tokio::spawn(async move {
            let mut events = Vec::new();
            while let Ok(event) = events_rx.recv().await {
                if let NetEvent::VoiceTransportChanged { server, state, transition } = event {
                    assert_eq!(server, "rig:64738");
                    events.push((ms(), state, transition));
                }
            }
            events
        });
        // Speech and commands on their own timeline, next to the connection.
        let mut script: Vec<(std::time::Duration, Option<ConnectionCommand>)> =
            rig.speech_at.iter().map(|&at| (at, None)).chain(rig.commands.into_iter().map(|(at, c)| (at, Some(c)))).collect();
        script.sort_by_key(|(at, _)| *at);
        let driver = async move {
            for (at, command) in script {
                tokio::time::sleep_until(start + at).await;
                match command {
                    Some(command) => commands_tx.send(command).await.unwrap(),
                    None => {
                        for i in 0..crate::audio::FRAME_SAMPLES * 5 {
                            let _ = capture.push(((i as f32 * 0.05).sin() * 8000.0) as i16);
                        }
                    }
                }
            }
            // Keeps the command channel open until the connection ends.
            std::future::pending::<()>().await;
        };
        let voice_setup = VoiceSetup { peer: server_addr };
        tokio::select! {
            () = drive_connection(connection, outcome, &events_tx, commands_rx, Some(voice_setup), local, audio) => {}
            () = driver => unreachable!(),
        }
        drop(events_tx);
        let mut seen = server.await.unwrap();
        seen.transport_events = collector.await.unwrap();
        seen
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_starts_with_the_keys_held_and_silent_during_an_echo_test() {
        let talk = HeldKeys { push_to_talk: true, ..Default::default() };
        let mute = HeldKeys { push_to_mute: true, ..Default::default() };
        for (transmit_mode, held, echo_test, is_heard) in [
            (TransmitMode::Ptt, talk, false, true),
            (TransmitMode::Ptt, HeldKeys::default(), false, false),
            (TransmitMode::Continuous, HeldKeys::default(), false, true),
            (TransmitMode::Continuous, mute, false, false),
            (TransmitMode::Continuous, HeldKeys::default(), true, false),
            (TransmitMode::Ptt, talk, true, false),
        ] {
            let second = std::time::Duration::from_secs(1);
            let rig = TransportRig { end: 2 * second, speech_at: vec![second], transmit_mode, held, echo_test, ..Default::default() };
            let seen = run_transport_rig(rig).await;
            assert_eq!(!seen.udp_audio.is_empty(), is_heard, "{transmit_mode:?} {held:?} echo test: {echo_test}");
        }
    }

    /// The UDP ping goes with the TCP keep-alive ping: one right before each TCP ping, every 5 s, and
    /// none in between (rumble's former 1 s UDP ping timer is gone). UDP works, so nothing falls back.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_sends_a_udp_ping_with_every_tcp_ping() {
        let seen = run_transport_rig(TransportRig { end: std::time::Duration::from_secs(61), ..Default::default() }).await;
        assert_eq!(seen.tcp_pings.len(), 12, "{seen:?}");
        assert_eq!(seen.udp_pings, seen.tcp_pings, "one UDP ping at each TCP ping, none in between: {seen:?}");
        assert!(seen.tcp_pings.windows(2).all(|w| w[1] - w[0] == 5_000), "{:?}", seen.tcp_pings);
        assert!(seen.tunnel_pings.is_empty());
        let states: Vec<_> = seen.transport_events.iter().map(|(_, state, transition)| (*state, *transition)).collect();
        assert_eq!(
            states,
            vec![(VoiceTransportState::Udp { confirmed: false }, None), (VoiceTransportState::Udp { confirmed: true }, None)],
            "starts on UDP, then UDP is confirmed both ways"
        );
    }

    /// Force TCP: captured voice goes through the tunnel, the UDP socket receives nothing at all, and a
    /// tunnelled ping goes with every keep-alive tick.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_force_tcp_sends_no_udp_ping_and_tunnels_voice() {
        let rig = TransportRig {
            force_tcp: true,
            end: std::time::Duration::from_secs(31),
            speech_at: vec![std::time::Duration::from_secs(2), std::time::Duration::from_secs(20)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert!(seen.udp_datagrams.is_empty(), "{seen:?}");
        assert!(seen.tunnel_audio.len() >= 8, "{seen:?}");
        assert_eq!(seen.tunnel_pings, seen.tcp_pings);
        assert_eq!(seen.transport_events, vec![(0, VoiceTransportState::Forced, None)]);
    }

    /// The server never counts our datagrams and never answers over UDP: at the TCP pong of 25 s (more
    /// than 20 s and 4 pings without a rise) voice falls back to the tunnel, the server is to be
    /// remembered, one tunnelled ping goes out at once, voice then goes through the tunnel, and UDP pings
    /// continue.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_falls_back_when_the_server_counts_nothing() {
        let rig = TransportRig {
            udp_works: |_| false,
            end: std::time::Duration::from_secs(46),
            speech_at: vec![std::time::Duration::from_secs(2), std::time::Duration::from_secs(30)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        let fell_back: Vec<_> = seen.transport_events.iter().filter(|(_, _, transition)| transition.is_some()).collect();
        assert_eq!(
            fell_back,
            vec![&(
                25_000,
                VoiceTransportState::Fallback(FallbackReason::CannotSendOrReceive),
                Some(TransportTransition::FellBack { remember: true })
            )],
            "{seen:?}"
        );
        assert_eq!(fell_back[0].2.unwrap().memory_update(), Some(true));
        // Voice before the fallback went over UDP (and was lost), after it through the tunnel.
        assert!(TransportSeen::count_between(&seen.udp_datagrams, 2_000, 2_500) >= 4, "{seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.tunnel_audio, 0, 25_000), 0);
        assert!(TransportSeen::count_between(&seen.tunnel_audio, 30_000, 31_000) >= 4, "{seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.udp_datagrams, 30_001, 31_000), 0, "no voice over UDP on the fallback (the 30 s datagram is the ping)");
        // One tunnelled ping at the fallback, then one per tick; the UDP probe goes on.
        assert_eq!(seen.tunnel_pings, vec![25_000, 30_000, 35_000, 40_000, 45_000]);
        assert_eq!(TransportSeen::count_between(&seen.udp_datagrams, 26_000, 46_000), 4, "a UDP ping per tick on the fallback");
    }

    /// UDP is blocked for the first minute, then works: voice falls back at 25 s and returns once both
    /// directions counted 4 datagrams since the fallback; the return clears the server's mark, and voice
    /// goes over UDP again.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_returns_to_udp() {
        let rig = TransportRig {
            udp_works: |elapsed| elapsed >= std::time::Duration::from_secs(60),
            end: std::time::Duration::from_secs(101),
            speech_at: vec![std::time::Duration::from_secs(95)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        let transitions: Vec<_> = seen.transport_events.iter().filter_map(|(at, _, transition)| transition.map(|t| (*at, t))).collect();
        assert_eq!(transitions.len(), 2, "{seen:?}");
        assert_eq!(transitions[0], (25_000, TransportTransition::FellBack { remember: true }));
        let (returned_at, recovered) = transitions[1];
        assert_eq!(recovered, TransportTransition::Recovered);
        assert_eq!(recovered.memory_update(), Some(false));
        // Pings counted at 60, 65, 70, 75 s; our count of the echoes reaches 4 at the 75 s or 80 s pong.
        assert!((75_000..=80_000).contains(&returned_at), "returned at {returned_at} ms");
        assert!(TransportSeen::count_between(&seen.udp_audio, 95_000, 96_000) >= 4, "voice over UDP again: {seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.tunnel_audio, 95_000, 96_000), 0);
        assert!(seen.tunnel_pings.iter().all(|&t| t <= returned_at), "no tunnelled ping after the return");
    }

    /// A server remembered as UDP-broken: voice starts on the tunnel (`Fallback(RememberedBroken)` at the
    /// start, without a transition, so no chat line) and UDP is probed; it works here, so voice returns.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_starts_on_the_tunnel_for_a_remembered_server() {
        let rig = TransportRig {
            udp_known_broken: true,
            end: std::time::Duration::from_secs(31),
            speech_at: vec![std::time::Duration::from_secs(1)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert_eq!(seen.transport_events[0], (0, VoiceTransportState::Fallback(FallbackReason::RememberedBroken), None));
        assert!(TransportSeen::count_between(&seen.tunnel_audio, 1_000, 2_000) >= 4, "{seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.udp_audio, 0, 2_000), 0);
        assert_eq!(seen.tunnel_pings.first(), Some(&5_000), "a tunnelled ping with each tick while on the tunnel");
        assert!(!seen.udp_pings.is_empty(), "UDP is probed from the start");
        assert!(
            seen.transport_events.iter().any(|(_, _, transition)| *transition == Some(TransportTransition::Recovered)),
            "UDP works, so voice returns and the mark is cleared: {seen:?}"
        );
    }

    /// Force TCP switched during the connection applies at once: on, a tunnelled ping goes out right
    /// away, UDP pings stop and voice moves to the tunnel; off, the UDP probe restarts and voice is back
    /// on UDP. Neither change is a transition (no chat line, no memory update).
    #[tokio::test(start_paused = true)]
    async fn set_force_tcp_applies_to_the_running_connection() {
        let rig = TransportRig {
            end: std::time::Duration::from_secs(61),
            speech_at: vec![std::time::Duration::from_secs(33), std::time::Duration::from_secs(53)],
            commands: vec![
                (std::time::Duration::from_millis(31_000), ConnectionCommand::SetForceTcp(true)),
                (std::time::Duration::from_millis(41_000), ConnectionCommand::SetForceTcp(false)),
            ],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert!(seen.transport_events.iter().all(|(_, _, transition)| transition.is_none()), "{seen:?}");
        assert!(seen.transport_events.contains(&(31_000, VoiceTransportState::Forced, None)), "{seen:?}");
        assert!(seen.transport_events.contains(&(41_000, VoiceTransportState::Udp { confirmed: false }, None)), "{seen:?}");
        assert_eq!(seen.tunnel_pings, vec![31_000, 35_000, 40_000]);
        assert_eq!(TransportSeen::count_between(&seen.udp_pings, 31_000, 41_000), 0, "no UDP ping under Force TCP");
        assert_eq!(TransportSeen::count_between(&seen.udp_pings, 41_000, 61_000), 4, "the probe restarts");
        assert!(TransportSeen::count_between(&seen.tunnel_audio, 33_000, 34_000) >= 4, "{seen:?}");
        assert!(TransportSeen::count_between(&seen.udp_audio, 53_000, 54_000) >= 4, "{seen:?}");
    }

    /// A pre-1.5 server does not read the protobuf UDP ping: none is sent, so the policy counts no ping
    /// and never falls back or marks the server (librumble WP-L05 "Deviations").
    #[tokio::test(start_paused = true)]
    async fn drive_connection_sends_no_udp_ping_on_a_legacy_session() {
        let rig = TransportRig { legacy_server: true, udp_works: |_| false, end: std::time::Duration::from_secs(61), ..Default::default() };
        let seen = run_transport_rig(rig).await;
        assert_eq!(seen.tcp_pings.len(), 12);
        assert!(seen.udp_datagrams.is_empty(), "{seen:?}");
        assert!(seen.tunnel_pings.is_empty());
        // STEP 9.8: no transport is reported on a legacy session, so the roster shows no icon.
        assert!(seen.transport_events.is_empty(), "{seen:?}");
    }

    /// STEP 9.8: Force TCP on a pre-1.5 server reports nothing either (the icon stays hidden there).
    #[tokio::test(start_paused = true)]
    async fn drive_connection_reports_no_transport_on_a_legacy_session_under_force_tcp() {
        let rig = TransportRig {
            legacy_server: true,
            force_tcp: true,
            udp_works: |_| false,
            end: std::time::Duration::from_secs(21),
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert!(seen.transport_events.is_empty(), "{seen:?}");
        assert!(seen.udp_datagrams.is_empty(), "{seen:?}");
    }
}
