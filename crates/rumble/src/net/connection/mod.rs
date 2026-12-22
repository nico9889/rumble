//! A connection that is up, from the end of the handshake to its end.

mod voice_link;

use mumble_client::connect::Timeouts;
use mumble_client::connection::{Connection, Event};
use mumble_client::handshake::HandshakeOutcome;
use mumble_client::message::Message;
use mumble_client::mumble_proto::tcp::{
    self, permission_denied, ChannelRemove, ChannelState, PermissionDenied, PermissionQuery, QueryUsers, RequestBlob, TextMessage, UserList, UserRemove, UserState,
};
use mumble_client::permissions::Permissions;
use mumble_client::ping;
use mumble_client::tcp::MessageType;
use mumble_client::transport::VoiceRoute;
use mumble_client::voice::CryptSetupUpdate;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UdpSocket;
use tokio::time::Instant as ClockInstant;

use crate::audio::levels::VoiceLevels;
use crate::net::access_rules::RulesQuestions;
use crate::net::bans::{BanAnswer, BanQuestions};
use crate::net::command::{ConnectionCommand, StatsScope, UserContent};
use crate::net::connection_report::{ConnectionReport, Latency, ServerFacts};
use crate::net::event::NetEvent;
use crate::net::listening::listening_volume;
use crate::net::reconnect::{DisconnectCause, OwnChannels};
use crate::net::registered_users::RegisteredUser;
use crate::net::start::{AudioHandles, Carried};
use crate::net::user_stats::UserStats;
use crate::net::voice::{self, Destination, Transport, TransportTransition, VoicePath, VoiceSetup, VoiceTransportState};
use crate::net::voice_targets::VoiceTargets;
use crate::net::{PacketCount, Packets};
use voice_link::{destination_for, handle_voice_incoming, note_priority, refuse_outgoing_voice, report_transport, report_voice_limit, send_tunnel_ping};

/// How many events may wait for the interface before a connection stops reading from the server. TCP then holds the server
/// back. The channel itself has no limit: a full one would stop the voice and the pings, and for good if the interface was
/// waiting for the network thread to end.
const MAX_WAITING_EVENTS: usize = 256;

/// How often a connection that stopped reading looks whether the interface has caught up.
const CATCH_UP_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// Reports the connection as established, replays the handshake's initial channel/user roster burst
/// (§6.1 point 3 — `HandshakeOutcome::channel_states`/`user_states`), then loops on the ongoing event
/// stream (periodic keepalive `Ping`, `Connection::next_event`, and incoming `ConnectionCommand`s) until
/// the server closes the connection, an error occurs, or the task is aborted by a `Disconnect` command.
/// Generic over the transport so it's testable with `tokio::io::duplex` instead of a real socket, unlike
/// `run_connection`'s TCP+TLS setup.
pub(super) async fn drive_connection<S: AsyncRead + AsyncWrite + Unpin>(
    mut connection: Connection<S>,
    mut outcome: HandshakeOutcome,
    events: &async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    voice_setup: Option<VoiceSetup>,
    carried: &mut Carried,
    audio: AudioHandles,
) -> DisconnectCause {
    let Carried { options: voice_options, self_audio, transport: transport_start, held, .. } = carried.clone();
    // STEP 9.21: where the previous connection to this server left the user, if this one replaces it.
    let return_to = carried.channel.take();
    let listen_to = std::mem::take(&mut carried.listened);
    let mut own_channels = OwnChannels::default();
    // Set by a kick or ban, which the server follows by closing the connection.
    let mut removed: Option<DisconnectCause> = None;
    let mut ban_questions = BanQuestions::default();
    let mut rules_questions = RulesQuestions::default();
    let my_session = outcome.session;
    let mut server_facts = ServerFacts::new(outcome.server_version.as_ref(), outcome.max_bandwidth);
    let peer = voice_setup.as_ref().map(|setup| setup.peer);
    let (mut tcp_latency, mut udp_latency) = (Latency::default(), Latency::default());
    // The server's count of the voice packets that reached it.
    let mut received_by_server = PacketCount::default();
    let _ = events.send(NetEvent::ServerConnected { session: my_session }).await;
    // Bugfix: `HandshakeOutcome::welcome_text` was already decoded by `librumble` (`ServerSync.
    // welcome_text`) but never read — see `NetEvent::WelcomeText`'s doc.
    if let Some(welcome_text) = outcome.welcome_text.as_deref().filter(|text| !text.is_empty()) {
        let _ = events.send(NetEvent::WelcomeText(welcome_text.to_string())).await;
    }

    // A `uint64` here only: every permission fits in the 32 bits `PermissionQuery` uses.
    if let Some(bits) = outcome.permissions {
        let permissions = Permissions::from_bits((bits & u64::from(u32::MAX)) as u32);
        let _ = events.send(NetEvent::PermissionsGranted { channel_id: 0, permissions }).await;
    }

    // STEP 6b: built from `&outcome` before the roster-burst replay below moves `outcome.channel_states`/
    // `user_states` out by value. `voice_setup` is `None` for every `tokio::io::duplex`-based test
    // below and whenever `run_connection` didn't ask for voice at all — `udp_socket`/`voice_path` then
    // stay `None` for the connection's whole lifetime, and every `select!` branch below that touches
    // them is gated on `.is_some()` so it's simply never polled (`tokio::select!`'s `if` guard), not
    // merely a no-op.
    // STEP 7.5: the capture ring's channel count (`1` mono, `2` stereo — real or duplicated-from-mono,
    // see `audio::capture::CaptureChannels`'s doc) is a stream-level fact read once here, the same way
    // `playback_channels` is read just below for `Mixer` — `1` when there's no audio device at all
    // (`voice_path` still starts in that case; it just never gets fed any real capture, same as before
    // this STEP), never a `VoiceOptions` field (see `VoicePath::update_options`'s doc for why).
    let capture_channels = audio
        .endpoints
        .as_ref()
        .map(|endpoints| endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner).capture_channels)
        .unwrap_or(1);
    // STEP 9.9 (WP-R03 D-7): the handshake's `CryptSetup` carries the voice key and nonces. It is taken
    // out of `outcome` into a local that lends it to `VoicePath::start` and is dropped (and the copy
    // zeroed) at the end of this block, on every path: started, failed, or no voice at all. Since STEP
    // 9.12 the value is librumble's `SecretCryptSetup`, which wipes itself on drop (WP-L07), so the
    // `Zeroizing` guard of STEP 9.9 is gone; the `take()` stays so the key does not live on in
    // `outcome` for the whole connection.
    let (udp_socket, mut voice_path): (Option<UdpSocket>, Option<VoicePath>) = {
        let crypt_setup = outcome.crypt_setup.take();
        match voice_setup {
            Some(setup) => match VoicePath::start(
                &setup,
                crypt_setup.as_ref(),
                outcome.server_version.as_ref(),
                voice_options.within_bandwidth(server_facts.max_bandwidth()),
                audio.level_stats.clone(),
                capture_channels,
                &transport_start,
            )
            .await
            {
                Ok((socket, path)) => (Some(socket), Some(path)),
                Err(e) => {
                    let reason = e.to_string();
                    tracing::warn!("voice path unavailable: {reason}");
                    let _ = events.send(NetEvent::VoiceUnavailable { reason }).await;
                    (None, None)
                }
            },
            None => (None, None),
        }
    };
    // Review M9: the voice path starts in the user's self-mute state (deafened implies muted, as in the
    // official client) before its first pump tick, and capture audio buffered while disconnected is
    // dropped, so nothing recorded before this connection (or while muted) is ever transmitted.
    if let Some(path) = voice_path.as_mut() {
        path.set_self_mute(self_audio.mute || self_audio.deaf);
        path.set_push_to_mute(held.push_to_mute);
        if held.whisper {
            // The users have new sessions. What was meant for a few must not reach the channel until the key's audience
            // is known again.
            path.start_with_nobody();
        }
        if let Some(endpoints) = audio.endpoints.as_ref() {
            let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let dropped = crate::audio::capture::discard_buffered(&mut guard.capture, capture_channels);
            tracing::debug!(dropped, "stale capture samples dropped at voice start");
        }
    }
    // WP-R02 part 2: the voice transport the connection starts with (UDP, the tunnel for a server
    // remembered as UDP-broken, or Force TCP), reported once now and then on every change.
    let server = transport_start.server;
    let mut reported_transport: Option<VoiceTransportState> = None;
    let mut reported_limit = None;
    if let Some(path) = voice_path.as_ref() {
        report_transport(path.transport_state(), &mut reported_transport, None, &server, events).await;
        report_voice_limit(&voice_options, server_facts.max_bandwidth(), &mut reported_limit, events).await;
    }
    let mut udp_recv_buf = [0u8; 2048];
    // Servers older than Mumble 1.5 only accept the legacy voice format, which librumble does not send by
    // design (`LegacySendingNotSupported`; owner decision recorded in PLAN.md). The first refusal shows one
    // notice and stops outgoing voice for this connection; receiving voice, chat and the roster keep working.
    let mut outgoing_voice_refused = false;

    // STEP 6b: `Mixer` is sized from the output device's own channel count (`audio::AudioController`'s
    // doc) — `None` whenever no voice I/O was available at startup, in which case the pump tick below
    // simply never touches capture/playback (same "state stays None, branch does nothing" pattern as
    // `voice_path`/`udp_socket` above).
    let mut mixer = audio.endpoints.as_ref().map(|endpoints| {
        let channels = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner).playback_channels;
        crate::audio::mixer::Mixer::new(crate::audio::FRAME_SAMPLES, channels)
    });
    let mut playback_block: Vec<f32> = Vec::new();
    // STEP 6c phase 3: reused across ticks like `playback_block` -- the far-end reference signal fed
    // to `VoicePath::process_render`, converted from `Mixer::last_rendered_mono`'s `f32` to the `i16`
    // the DSP pipeline works in.
    let mut far_end_scratch: Vec<i16> = Vec::new();
    // The packets one pump tick captured, reused across ticks (CLAUDE.md hot-path rule).
    let mut outgoing = voice::OutgoingFrames::default();
    let mut ptt_down = held.push_to_talk;
    let mut self_deaf = self_audio.deaf;
    // STEP 6c: the local user's last-reported `NetEvent::TalkingChanged` value, so the pump tick
    // below only sends on an actual edge — mirrors how the jitter buffer only reports remote
    // speakers' talk-spurt *boundaries*, not their steady-state per tick.
    let mut reported_local_talking = None;
    let mut voice_targets = VoiceTargets::default();
    // It forgets a session on `UserRemove`, since the server recycles session ids: upstream PR #7402.
    let mut levels = VoiceLevels::default();

    // The server keeps no mute state across sessions: tell it right away, before the roster burst, so
    // other users never see this user unmuted. A failed send also breaks `next_event` below, which
    // reports the disconnect.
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

    for channel_state in outcome.channel_states {
        own_channels.channel_state(&channel_state);
        let _ = events.send(NetEvent::ChannelState(channel_state)).await;
    }
    // STEP 9.9 (WP-R03 D-5): the users the handshake announced are the sessions whose voice plays.
    if let Some(path) = voice_path.as_mut() {
        for session in outcome
            .user_states
            .iter()
            .filter_map(|user_state| user_state.session)
        {
            path.add_known_session(session);
        }
    }
    for user_state in outcome.user_states {
        if user_state.session == Some(my_session) {
            own_channels.user_state(&user_state);
        }
        note_priority(&mut levels, &user_state);
        let _ = events.send(NetEvent::UserState(user_state)).await;
    }
    let _ = events.send(NetEvent::InitialSyncComplete).await;
    if let Some(last) = return_to.filter(|last| own_channels.should_return_to(last)) {
        let user_state = UserState { session: Some(my_session), channel_id: Some(last.id), ..Default::default() };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to ask for the previous channel: {e}");
        }
    }
    if let Some(listening) = own_channels.listen_again(&listen_to) {
        let user_state = UserState { session: Some(my_session), ..listening };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to ask for the listened channels: {e}");
        }
    }

    // Keep-alive and dead-connection detection, librumble's `ping::KeepAlive` (WP-L03): a TCP `Ping`
    // every 5 s, the first one 5 s from now; a tick that finds 4 unanswered (`ping::MAX_IN_FLIGHT_PINGS`,
    // the original client's `iMaxInFlightTCPPings`, checked in `ServerHandler::sendPingInternal`) ends the
    // connection. Catches a peer that vanished without closing the socket, which the OS would otherwise
    // only notice after its own (minutes-long) TCP retransmission timeout. A late tick (stalled process)
    // is delayed, not burst, so a stall cannot count several pings at once and drop a healthy server.
    // WP-R02 part 2: the same tick also sends the voice pings the transport policy asks for (a UDP ping
    // unless Force TCP is on, a tunnelled one while voice is on the tunnel), replacing rumble's own 1 s
    // UDP ping timer; every TCP pong feeds the policy.
    let mut keepalive = ping::KeepAlive::new(&Timeouts::default());
    let mut timestamp: u64 = 0;

    // STEP 6b: drains capture, encodes+sends whatever's ready, and refills the playback ring, every
    // `audio::FRAME_MS`. Ticks even with no voice path (`if voice_path.is_some()` below gates whether
    // it does anything).
    let mut voice_pump_timer = tokio::time::interval(std::time::Duration::from_millis(crate::audio::FRAME_MS));
    voice_pump_timer.tick().await;

    let reason = 'connection: loop {
        let interface_is_behind = events.len() >= MAX_WAITING_EVENTS;
        if interface_is_behind {
            // A pong could be among what is not read now: its absence says nothing about the server.
            keepalive.on_pong();
        }
        // `biased;`: the arms are polled in the order written, not at random. The two periodic voice
        // timers come first: each is ready at most once per period, so they cannot starve the others,
        // and a busy TCP stream can no longer delay the 20 ms voice pump. `next_event` comes before the
        // keep-alive tick, so a pong that has already arrived is counted before a tick that would
        // otherwise find it missing (librumble's `ping` docs). Both arms are cancel-safe.
        tokio::select! {
            biased;
            _ = voice_pump_timer.tick(), if voice_path.is_some() => {
                let path = voice_path.as_mut().unwrap();

                // STEP 6b: capture drain + playback render both happen here, synchronously, while
                // holding the `VoiceEndpoints` mutex guard -- `drain_capture`/`Mixer::render` never
                // await, so the guard is dropped before the `socket.send` below, never held across an
                // `.await` (a `std::sync::Mutex` guard must not be). The playback refill only happens
                // if there's room for a full block: the ring's own fill level *is* the playback
                // device's consumption clock, observed from this safe (non-realtime-thread) side, so
                // skipping a render when the ring is already full enough makes this pump's refill rate
                // converge on the device rate by itself (see `net::voice`'s and `audio::playback`'s
                // module docs).
                // STEP 7.2: while the echo test uses the rings, this connection's own capture-drain/send
                // *and* incoming-audio render both stand down (one physical ring pair, one user at a time).
                outgoing.clear();
                if let Some(endpoints) = audio.endpoints.as_ref() {
                    let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.echo_test {
                        path.stop_speaking(&mut outgoing);
                    } else {
                        path.drain_capture(&mut guard.capture, ptt_down, ClockInstant::now().into_std(), &mut outgoing);
                    }

                    if let Some(mixer) = mixer.as_mut().filter(|_| !guard.echo_test) {
                        let block_len = guard.playback_channels * crate::audio::FRAME_SAMPLES;
                        if guard.playback.slots() >= block_len {
                            let i_talk_first = carried.options.lower_others_with_priority && path.is_transmitting() && levels.has_priority(my_session);
                            levels.set_lowered_by_me(i_talk_first);
                            levels.set_lower_listened(carried.options.lower_listened_channels);
                            levels.set_whispers_only_from_friends(carried.options.whispers_only_from_friends);
                            mixer.render(path.jitter_mut(), ClockInstant::now().into_std(), &mut playback_block, &levels, audio.output.value());
                            // Deafened: still render (so the jitter buffer keeps draining normally
                            // and remote speakers still correctly report talking/not-talking) but
                            // discard the mixed audio instead of pushing it to the device -- silence,
                            // without letting each speaker's queue build up a backlog while deaf.
                            if !self_deaf {
                                let _ = guard.playback.push_partial_slice(&playback_block);

                                // STEP 6c phase 3: feeds the AEC's render-side pipeline with exactly
                                // what was just pushed to the device -- the mono pre-interleave mix
                                // (`Mixer::last_rendered_mono`'s doc explains why that tap point, not
                                // the per-device-channel expansion). Only when actually played: a
                                // self-deafened block never reaches the speaker, so there's no real
                                // echo to model and feeding it as one would misinform the estimate.
                                far_end_scratch.clear();
                                far_end_scratch
                                    .extend(mixer.last_rendered_mono().iter().map(|&s| crate::audio::convert::saturate_to_i16(s)));
                                path.process_render(&far_end_scratch);

                                // Delay estimate: `sonora`'s own doc defines this as
                                // `(t_render - t_analyze) + (t_process - t_capture)`, approximated
                                // here by how much audio waits in the two rings plus a fixed margin for
                                // device I/O latency neither ring accounts for. Recomputed every tick
                                // -- it's not a constant, it tracks the actual buffered depth, which
                                // drifts with device/scheduling jitter.
                                const DEVICE_IO_MARGIN_MS: f64 = 20.0;
                                path.set_echo_delay_ms((guard.buffered_ms() + DEVICE_IO_MARGIN_MS).round() as i32);
                            }
                        }
                    }
                }

                let socket = udp_socket.as_ref().unwrap();
                if outgoing_voice_refused {
                    outgoing.clear();
                }
                for (pcm, is_terminator) in outgoing.iter() {
                    // Bugfix: this used to always go straight to the UDP socket regardless of
                    // confirmed state, so voice silently stopped working entirely whenever real UDP
                    // was lost (e.g. a restrictive NAT/firewall) — even though the TCP `UDPTunnel`
                    // fallback (`Connection::send_udp_tunnel`) has existed since STEP 6b for exactly
                    // this case, nothing ever routed through it.
                    // WP-R02 part 2: librumble's transport policy decides per frame (`path.route()`);
                    // the keep-alive tick keeps probing UDP while voice is on the tunnel, so voice
                    // returns to UDP on its own once UDP works again. A dropped UDP datagram stays
                    // best-effort (never fatal, matching real-world UDP semantics); a failed tunnel
                    // write is a broken TCP stream — same fatal treatment as every other `connection.*`
                    // call in this loop, since a partial write corrupts the frame boundary for
                    // everything sent after it.
                    // WP-R02: the tunnel carries the plaintext packet, so the frame is encoded for the
                    // transport chosen here rather than once for both.
                    if path.route() == VoiceRoute::Udp {
                        match path.encode_frame(pcm, is_terminator) {
                            Ok(packet) => {
                                let _ = socket.send(packet).await;
                            }
                            Err(e) => {
                                if refuse_outgoing_voice(&e, &mut outgoing_voice_refused, events).await {
                                    break;
                                }
                                tracing::warn!("voice encode failed: {e}");
                            }
                        }
                        continue;
                    }
                    let payload = match path.encode_tunnel_frame(pcm, is_terminator) {
                        Ok(payload) => payload,
                        Err(e) => {
                            if refuse_outgoing_voice(&e, &mut outgoing_voice_refused, events).await {
                                break;
                            }
                            tracing::warn!("voice encode failed: {e}");
                            continue;
                        }
                    };
                    // Murmur silently drops tunnel payloads above 1024 bytes (ADR-0015 D-L9); the Opus cap
                    // keeps every frame below it, so this only guards against a future regression.
                    if payload.len() > voice::MAX_UDP_PACKET_SIZE {
                        tracing::warn!(len = payload.len(), "tunnelled voice frame exceeds MAX_UDP_PACKET_SIZE, dropped");
                        continue;
                    }
                    if let Err(e) = connection.send_udp_tunnel(payload).await {
                        // A locally refused frame never reached the wire: drop it, as UDP would.
                        if !e.is_fatal() {
                            tracing::warn!("tunnelled voice frame refused locally: {e}");
                            continue;
                        }
                        // Labeled: this `break` is inside the `for` loop above, not directly inside
                        // the outer `'connection: loop` — an unlabeled `break` here would only exit
                        // the `for`, silently continuing the connection with a broken TCP stream.
                        break 'connection Some(e.to_string());
                    }
                }

                // STEP 6c: the local user's talking indicator now follows `VoicePath`'s actual
                // transmit decision (`ptt_down` under `TransmitMode::Ptt`, the VAD gate under
                // `Voice`, always-on under `Continuous`) rather than the raw PTT key edge -- those
                // stopped being the same thing the moment `Voice`/`Continuous` existed. Only sent on
                // an actual change, same "edge, not steady-state" precedent as the remote-speaker
                // loop just below.
                let now_talking = path.talking_as();
                if now_talking != reported_local_talking {
                    reported_local_talking = now_talking;
                    let _ = events.send(NetEvent::TalkingChanged { session: my_session, talking: now_talking }).await;
                }

                // Remote speakers' talk-spurt boundaries -- accumulated by `JitterBuffer::push`
                // independently of whether a render happened to run this tick (see its own doc), so
                // this drains every tick regardless of the `voice_endpoints`/`mixer` branch above.
                // They wait there while the interface is behind.
                if !interface_is_behind {
                    for (session, talking) in path.jitter_mut().take_talking_changes() {
                        let _ = events.send(NetEvent::TalkingChanged { session, talking }).await;
                    }
                }
            }
            () = tokio::time::sleep(CATCH_UP_POLL), if interface_is_behind => {}
            event = connection.next_event(), if !interface_is_behind => match event {
                Ok(Event::Message(message)) => match *message {
                    Message::ChannelState(channel_state) => {
                        own_channels.channel_state(&channel_state);
                        let _ = events.send(NetEvent::ChannelState(channel_state)).await;
                    }
                    Message::ChannelRemove(channel_remove) => {
                        own_channels.channel_removed(channel_remove.channel_id);
                        let _ = events.send(NetEvent::ChannelRemove(channel_remove)).await;
                    }
                    Message::UserState(user_state) => {
                        if user_state.session == Some(my_session) {
                            own_channels.user_state(&user_state);
                        }
                        // STEP 9.9 (WP-R03 D-5): a user the server announces (new or updated) is a
                        // session whose voice plays; `UserRemove` below forgets it again.
                        if let (Some(path), Some(session)) = (voice_path.as_mut(), user_state.session) {
                            path.add_known_session(session);
                        }
                        note_priority(&mut levels, &user_state);
                        let _ = events.send(NetEvent::UserState(user_state)).await;
                    }
                    Message::UserRemove(user_remove) => {
                        if user_remove.session == my_session {
                            removed = Some(DisconnectCause::Removed { ban: user_remove.ban() });
                        }
                        // A departed user's `session` is exactly the `sender_session` their voice
                        // packets carried — drop their jitter buffer now instead of waiting out
                        // `SPURT_TIMEOUT` on a stream that will never receive its terminator.
                        // The Opus decoder goes too: a recycled session id must not inherit its state.
                        // STEP 9.9: and the session is no longer announced, so its voice stops playing.
                        if let Some(path) = voice_path.as_mut() {
                            path.forget_sender(user_remove.session);
                        }
                        // The server hands this session id to the next user who connects — Local
                        // Mute/Volume must not carry over to them.
                        levels.forget_session(user_remove.session);
                        let _ = events.send(NetEvent::UserRemove(user_remove)).await;
                    }
                    Message::PermissionQuery(answer) => {
                        // One message can carry both: "forget everything", then the channel asked about last.
                        if answer.flush() {
                            let _ = events.send(NetEvent::PermissionsDropped).await;
                        }
                        if let (Some(channel_id), Some(bits)) = (answer.channel_id, answer.permissions) {
                            let permissions = Permissions::from_bits(bits);
                            let _ = events.send(NetEvent::PermissionsGranted { channel_id, permissions }).await;
                        }
                    }
                    Message::BanList(present) => {
                        match ban_questions.answered(present) {
                            BanAnswer::Outdated => {}
                            BanAnswer::List(bans) => {
                                let _ = events.send(NetEvent::BanList(bans)).await;
                            }
                            BanAnswer::Update { list, kicks } => {
                                let mut sent = connection.send_raw(MessageType::BanList, &list).await;
                                for (session, reason) in kicks {
                                    if sent.is_ok() {
                                        let user_remove = UserRemove { session, reason: Some(reason), ban: Some(false), ..Default::default() };
                                        sent = connection.send_raw(MessageType::UserRemove, &user_remove).await;
                                    }
                                }
                                // The server does not say what it made of the list.
                                if sent.is_ok() {
                                    sent = connection.send_raw(MessageType::BanList, &ban_questions.ask()).await;
                                }
                                if let Err(e) = sent {
                                    break Some(e.to_string());
                                }
                            }
                        }
                    }
                    Message::Acl(present) => match rules_questions.answered(present) {
                        Ok(answer) => {
                            let _ = events.send(NetEvent::AccessRules(answer)).await;
                        }
                        Err([change, question]) => {
                            let mut sent = connection.send_raw(MessageType::Acl, &change).await;
                            if sent.is_ok() {
                                sent = connection.send_raw(MessageType::Acl, &question).await;
                            }
                            if let Err(e) = sent {
                                break Some(e.to_string());
                            }
                        }
                    },
                    Message::QueryUsers(answer) => {
                        let names = answer.ids.into_iter().zip(answer.names).collect();
                        let _ = events.send(NetEvent::RegisteredNames(names)).await;
                    }
                    Message::UserList(list) => {
                        let users = list.users.into_iter().map(RegisteredUser::from).collect();
                        let _ = events.send(NetEvent::RegisteredUsers(users)).await;
                    }
                    Message::UserStats(answer) => {
                        if let Some(session) = answer.session {
                            let stats = Box::new(UserStats::from(&answer));
                            let _ = events.send(NetEvent::UserStats { session, stats }).await;
                        }
                    }
                    Message::PermissionDenied(permission_denied) => {
                        if permission_denied.permission == Some(Permissions::BAN.bits()) {
                            ban_questions.refused();
                        }
                        if permission_denied.permission == Some(Permissions::WRITE.bits()) {
                            rules_questions.refused(permission_denied.channel_id);
                        }
                        let _ = events.send(NetEvent::PermissionDenied(permission_denied)).await;
                    }
                    Message::TextMessage(text_message) => {
                        let _ = events.send(NetEvent::TextMessage(text_message)).await;
                    }
                    Message::ServerConfig(server_config) => {
                        tracing::debug!(allow_html = ?server_config.allow_html, "server config received");
                        let limit = server_facts.max_bandwidth();
                        server_facts.apply(&server_config);
                        if server_facts.max_bandwidth() != limit {
                            let limited = carried.options.within_bandwidth(server_facts.max_bandwidth());
                            if let Some(path) = voice_path.as_mut() {
                                if limited != carried.options.within_bandwidth(limit) {
                                    path.update_options(limited);
                                }
                                report_voice_limit(&carried.options, server_facts.max_bandwidth(), &mut reported_limit, events).await;
                            }
                        }
                        // Bugfix: `ServerConfig.welcome_text` is the other place the original client
                        // reads the welcome text from (`MainWindow::msgServerConfig`, alongside
                        // `msgServerSync`) — see `NetEvent::WelcomeText`'s doc for why both matter.
                        if let Some(welcome_text) = server_config.welcome_text.as_deref().filter(|text| !text.is_empty()) {
                            let _ = events.send(NetEvent::WelcomeText(welcome_text.to_string())).await;
                        }
                        let _ = events.send(NetEvent::ServerConfig(server_config)).await;
                    }
                    // §6.1 point 4 shapes 2/3 arriving over the *ongoing* connection (shape 1, the
                    // initial key exchange, was already consumed by `Connection::from_stream`). Shape
                    // 3 (`UnexpectedShape`) requires a reply carrying our own current encrypt IV
                    // (`Messages.cpp:1096-1098`).
                    Message::CryptSetup(crypt_setup) => {
                        // STEP 9.9 (WP-R03 D-7): this copy of the key material is wiped when the arm
                        // ends, also without a voice path and on the `break` below. Since STEP 9.12 it
                        // is librumble's self-wiping `SecretCryptSetup` (WP-L07), so no guard is needed.
                        if let Some(path) = voice_path.as_mut() {
                            match path.apply_crypt_setup_update(&crypt_setup) {
                                Ok(CryptSetupUpdate::UnexpectedShape) => {
                                    let reply = path.build_decrypt_iv_reply();
                                    if let Err(e) = connection.send_raw(MessageType::CryptSetup, &reply).await {
                                        break Some(e.to_string());
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => tracing::warn!("bad CryptSetup: {e}"),
                            }
                        }
                    }
                    // Incoming tunnelled voice: a plaintext voice packet (WP-R02), decoded without
                    // decryption by `VoicePath::handle_incoming`, so it never triggers a resync request.
                    Message::UdpTunnel(payload) => {
                        if let Some(path) = voice_path.as_mut() {
                            let resend_resync = handle_voice_incoming(path, &payload, Transport::Tunnel, &mut udp_latency);
                            if resend_resync {
                                let reply = voice::build_resync_request();
                                if let Err(e) = connection.send_raw(MessageType::CryptSetup, &reply).await {
                                    break Some(e.to_string());
                                }
                            }
                        }
                    }
                    // A Ping reply proves the server is still there (`ServerHandler::message`
                    // resets `iInFlightTCPPings` the same way). WP-R02 part 2: its `good` count (the
                    // server's count of our UDP datagrams) and ours feed the transport policy; a
                    // fallback sends one tunnelled ping at once, so that the server moves our incoming
                    // voice to TCP too (ADR-0052 D-10).
                    Message::Ping(ping) => {
                        keepalive.on_pong();
                        tcp_latency.answered(ping.timestamp(), ClockInstant::now());
                        received_by_server = PacketCount { good: ping.good(), late: ping.late(), lost: ping.lost() };
                        if let Some(path) = voice_path.as_mut() {
                            let transition = path.on_tcp_pong(&ping, ClockInstant::now());
                            if matches!(transition, Some(TransportTransition::FellBack { .. })) && path.ping_plan().tunnel {
                                if let Err(e) = send_tunnel_ping(&mut connection, path, timestamp).await {
                                    break Some(e.to_string());
                                }
                            }
                            if let Some(broken) = transition.and_then(TransportTransition::memory_update) {
                                carried.transport.udp_known_broken = broken;
                            }
                            report_transport(path.transport_state(), &mut reported_transport, transition, &server, events).await;
                        }
                    }
                    // Version/Authenticate/Reject/ServerSync only matter during the handshake
                    // (already consumed by `Connection::from_stream`). Everything else here is now
                    // decoded by `librumble` (STEP 5.7's dependency — see `mumble_client::message`'s
                    // doc) but not yet something `rumble` itself has a use for:
                    // `ContextAction(Modify)`/`VoiceTarget`/`RequestBlob`/
                    // `SuggestConfig`/`PluginDataTransmission` are all later-STEP admin/plugin
                    // territory, `CodecVersion` has no current consumer
                    // either. `Other` is any wire type outside the known catalog.
                    Message::Version(_)
                    | Message::Authenticate(_)
                    | Message::Reject(_)
                    | Message::ServerSync(_)
                    | Message::ContextActionModify(_)
                    | Message::ContextAction(_)
                    | Message::VoiceTarget(_)
                    | Message::CodecVersion(_)
                    | Message::RequestBlob(_)
                    | Message::SuggestConfig(_)
                    | Message::PluginDataTransmission(_)
                    | Message::Other(_) => {}
                },
                Ok(Event::Closed) => break None,
                Err(e) => break Some(e.to_string()),
            },
            tick = keepalive.tick() => match tick {
                ping::Tick::Ping => {
                    timestamp += 1;
                    // The voice pings go first, so the reply to this TCP ping usually counts them.
                    if let (Some(path), Some(socket)) = (voice_path.as_mut(), udp_socket.as_ref()) {
                        let plan = path.ping_plan();
                        if plan.tunnel {
                            if let Err(e) = send_tunnel_ping(&mut connection, path, timestamp).await {
                                break Some(e.to_string());
                            }
                        }
                        if plan.udp {
                            udp_latency.sent(timestamp, ClockInstant::now());
                            if let Err(e) = path.send_udp_ping(socket, timestamp).await {
                                tracing::warn!("voice ping failed: {e}");
                            }
                        }
                    }
                    let stats = voice_path.as_ref().map(VoicePath::ping_stats).unwrap_or_default();
                    tcp_latency.sent(timestamp, ClockInstant::now());
                    if let Err(e) = connection.send_ping(timestamp, &stats).await {
                        break Some(e.to_string());
                    }
                }
                ping::Tick::Dead { unanswered } => {
                    tracing::warn!(unanswered, "server stopped answering TCP pings");
                    break Some("Server is not responding to TCP pings.".to_string());
                }
            },
            result = async { udp_socket.as_ref().unwrap().recv(&mut udp_recv_buf).await }, if udp_socket.is_some() => {
                match result {
                    Ok(n) => {
                        let path = voice_path.as_mut().unwrap();
                        let resend_resync = handle_voice_incoming(path, &udp_recv_buf[..n], Transport::Udp, &mut udp_latency);
                        if resend_resync {
                            let reply = voice::build_resync_request();
                            if let Err(e) = connection.send_raw(MessageType::CryptSetup, &reply).await {
                                break Some(e.to_string());
                            }
                        }
                    }
                    // A UDP error is never fatal to the connection — the TCP control channel is
                    // unaffected.
                    Err(e) => tracing::warn!("UDP recv failed: {e}"),
                }
            }
            command = connection_commands.recv() => {
                let Ok(command) = command else { continue };
                carried.remember(&command);
                let result = match command {
                    ConnectionCommand::SetAutoReconnect(_) | ConnectionCommand::ReconnectNow => Ok(()),
                    ConnectionCommand::SetAccessTokens(tokens) => connection.send_access_tokens(tokens.as_slice()).await,
                    ConnectionCommand::DescribeConnection(answer) => {
                        let received = voice_path.as_ref().map(VoicePath::ping_stats).unwrap_or_default();
                        let report = ConnectionReport {
                            address: peer,
                            voice_bandwidth: voice_path.as_ref().map(|_| carried.options.within_bandwidth(server_facts.max_bandwidth()).network_bandwidth()),
                            transport: voice_path.as_ref().and_then(VoicePath::transport_state),
                            udp: udp_latency.ping(),
                            tcp: tcp_latency.ping(),
                            packets: Packets {
                                from_client: received_by_server,
                                to_client: PacketCount { good: received.good, late: received.late, lost: received.lost },
                            },
                            encryption: carried.encryption.clone(),
                            ..server_facts.report()
                        };
                        // Nobody waits for it any more if this fails.
                        let _ = answer.try_send(report);
                        Ok(())
                    }
                    ConnectionCommand::AddChannel(channel) => connection.send_raw(MessageType::ChannelState, &channel.into_message()).await,
                    ConnectionCommand::EditChannel { channel_id, edit } => {
                        connection.send_raw(MessageType::ChannelState, &edit.into_message(channel_id)).await
                    }
                    ConnectionCommand::RemoveChannel(channel_id) => {
                        connection.send_raw(MessageType::ChannelRemove, &ChannelRemove { channel_id }).await
                    }
                    ConnectionCommand::LinkChannels { channel_id, other } => {
                        let state = ChannelState { channel_id: Some(channel_id), links_add: vec![other], ..Default::default() };
                        connection.send_raw(MessageType::ChannelState, &state).await
                    }
                    ConnectionCommand::UnlinkChannels { channel_id, others } => {
                        let state = ChannelState { channel_id: Some(channel_id), links_remove: others, ..Default::default() };
                        connection.send_raw(MessageType::ChannelState, &state).await
                    }
                    ConnectionCommand::MoveToChannel(channel_id) => {
                        let user_state =
                            UserState { session: Some(my_session), channel_id: Some(channel_id), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetSelfMute(mute) => {
                        // Bugfix: this used to only ever reach the server — see `VoicePath::self_mute`'s
                        // doc for why a self-muted user kept actually transmitting.
                        if let Some(path) = voice_path.as_mut() {
                            path.set_self_mute(mute);
                        }
                        let user_state = UserState { session: Some(my_session), self_mute: Some(mute), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetSelfDeaf(deaf) => {
                        self_deaf = deaf;
                        let user_state = UserState { session: Some(my_session), self_deaf: Some(deaf), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SendTextMessage { channel_id, html } => {
                        let text_message = TextMessage { channel_id: vec![channel_id], message: html, ..Default::default() };
                        connection.send_text_message(&text_message).await
                    }
                    ConnectionCommand::SetPushToTalk(down) => {
                        // STEP 6c: no longer sends `NetEvent::TalkingChanged` directly -- under
                        // `TransmitMode::Ptt` the very next `voice_pump_timer` tick (at most
                        // `FRAME_MS` away) reports the real edge once `drain_capture` observes it;
                        // under `Voice`/`Continuous` this flag doesn't drive transmission at all, so
                        // reporting it here would have been misleading.
                        ptt_down = down;
                        Ok(())
                    }
                    ConnectionCommand::SetPushToMute(held) => {
                        if let Some(path) = voice_path.as_mut() {
                            path.set_push_to_mute(held);
                        }
                        Ok(())
                    }
                    ConnectionCommand::SetAudience(audience) => match voice_path.as_mut() {
                        Some(path) => {
                            let (destination, message) = destination_for(audience, &mut voice_targets);
                            // The server hears about the target before the voice for it.
                            let told = match message {
                                Some(message) => connection.send_raw(MessageType::VoiceTarget, &message).await,
                                None => Ok(()),
                            };
                            path.set_destination(if told.is_ok() { destination } else { Destination::Nobody });
                            told
                        }
                        None => Ok(()),
                    },
                    ConnectionCommand::UpdateVoiceOptions(options) => {
                        // A no-op if no voice path is active (e.g. no audio device was opened at
                        // startup) — same "settings apply where they can, silently skip where they
                        // can't" precedent as every other `ConnectionCommand` while disconnected.
                        if let Some(path) = voice_path.as_mut() {
                            path.update_options(options.within_bandwidth(server_facts.max_bandwidth()));
                            report_voice_limit(&options, server_facts.max_bandwidth(), &mut reported_limit, events).await;
                        }
                        Ok(())
                    }
                    ConnectionCommand::KickUser { session, reason } => {
                        let user_remove = UserRemove { session, reason: Some(reason), ban: Some(false), ..Default::default() };
                        connection.send_raw(MessageType::UserRemove, &user_remove).await
                    }
                    ConnectionCommand::MoveUserToChannel { session, channel_id } => {
                        let user_state = UserState { session: Some(session), channel_id: Some(channel_id), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::BanUser { session, reason } => {
                        let user_remove = UserRemove { session, reason: Some(reason), ban: Some(true), ..Default::default() };
                        connection.send_raw(MessageType::UserRemove, &user_remove).await
                    }
                    ConnectionCommand::RequestBanList => connection.send_raw(MessageType::BanList, &ban_questions.ask()).await,
                    ConnectionCommand::ChangeBans(change) => {
                        ban_questions.change(change);
                        connection.send_raw(MessageType::BanList, &ban_questions.ask()).await
                    }
                    ConnectionCommand::RequestAccessRules(channel_id) => connection.send_raw(MessageType::Acl, &rules_questions.ask(channel_id)).await,
                    ConnectionCommand::ChangeAccessRules { channel_id, change } => {
                        connection.send_raw(MessageType::Acl, &rules_questions.change(channel_id, change)).await
                    }
                    ConnectionCommand::FindRegisteredUser(name) => {
                        connection.send_raw(MessageType::QueryUsers, &QueryUsers { names: vec![name], ..Default::default() }).await
                    }
                    // An empty list is the question.
                    ConnectionCommand::RequestRegisteredUsers => connection.send_raw(MessageType::UserList, &UserList::default()).await,
                    ConnectionCommand::ChangeRegistration(change) => {
                        let sent = connection.send_raw(MessageType::UserList, &UserList::from(change)).await;
                        // The server does not say what it made of the change.
                        if sent.is_ok() { connection.send_raw(MessageType::UserList, &UserList::default()).await } else { sent }
                    }
                    ConnectionCommand::RegisterUser(session) => {
                        let user_state = UserState { session: Some(session), user_id: Some(0), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::RemoveContent { session, content } => {
                        let mut user_state = UserState { session: Some(session), ..Default::default() };
                        match content {
                            UserContent::Comment => user_state.comment = Some(String::new()),
                            UserContent::Avatar => user_state.texture = Some(Vec::new()),
                        }
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::QueryPermissions(channel_id) => {
                        let query = PermissionQuery { channel_id: Some(channel_id), ..Default::default() };
                        connection.send_raw(MessageType::PermissionQuery, &query).await
                    }
                    ConnectionCommand::SetMyAvatar(image) => {
                        let user_state = UserState { session: Some(my_session), texture: Some(image), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetMyComment(html) => {
                        let user_state = UserState { session: Some(my_session), comment: Some(html), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::RegisterMyself => {
                        // Any number means "register"; the server chooses the real one. Zero as in the official client.
                        let user_state = UserState { session: Some(my_session), user_id: Some(0), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::RequestContent(request) => {
                        connection.send_raw(MessageType::RequestBlob, &RequestBlob::from(request)).await
                    }
                    ConnectionCommand::RequestUserStats { session, scope } => {
                        let stats_only = (scope == StatsScope::Counters).then_some(true);
                        let request = tcp::UserStats { session: Some(session), stats_only, ..Default::default() };
                        connection.send_raw(MessageType::UserStats, &request).await
                    }
                    ConnectionCommand::SetUserMute { session, change } => {
                        let (mute, suppress) = change.wire_fields();
                        let user_state = UserState { session: Some(session), mute, suppress, ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetUserDeaf { session, deafened } => {
                        let user_state = UserState { session: Some(session), deaf: Some(deafened), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetPrioritySpeaker { session, enabled } => {
                        let user_state = UserState { session: Some(session), priority_speaker: Some(enabled), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::ToggleChannelListening { channel_id, listening } => {
                        let user_state = if listening {
                            UserState { session: Some(my_session), listening_channel_add: vec![channel_id], ..Default::default() }
                        } else {
                            UserState { session: Some(my_session), listening_channel_remove: vec![channel_id], ..Default::default() }
                        };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetListeningVolume { channel_id, volume } => {
                        let adjustment = vec![listening_volume(channel_id, volume)];
                        let user_state = UserState { session: Some(my_session), listening_volume_adjustment: adjustment, ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SendPrivateMessage { sessions, html } => {
                        let text_message = TextMessage { session: sessions, message: html, ..Default::default() };
                        connection.send_text_message(&text_message).await
                    }
                    ConnectionCommand::SendChannelMessage { channel_id, html, recursive } => {
                        let text_message = if recursive {
                            TextMessage { tree_id: vec![channel_id], message: html, ..Default::default() }
                        } else {
                            TextMessage { channel_id: vec![channel_id], message: html, ..Default::default() }
                        };
                        connection.send_text_message(&text_message).await
                    }
                    ConnectionCommand::SetLocalMute { session, muted } => {
                        levels.set_mute(session, muted);
                        Ok(())
                    }
                    ConnectionCommand::SetFriend { session, friend } => {
                        levels.set_friend(session, friend);
                        Ok(())
                    }
                    ConnectionCommand::SetLocalVolume { session, volume } => {
                        levels.set_volume(session, volume);
                        Ok(())
                    }
                    ConnectionCommand::SetForceTcp(force_tcp) => match voice_path.as_mut() {
                        Some(path) => {
                            let plan = path.set_force_tcp(force_tcp, ClockInstant::now());
                            report_transport(path.transport_state(), &mut reported_transport, None, &server, events).await;
                            if plan.tunnel {
                                send_tunnel_ping(&mut connection, path, timestamp).await
                            } else {
                                Ok(())
                            }
                        }
                        None => Ok(()),
                    },
                };
                if let Err(e) = result {
                    if e.is_fatal() {
                        break Some(e.to_string());
                    }
                    // A rejected send never reached the wire and the connection is intact: report it
                    // the way the server's own `TextTooLong` denial is reported and carry on.
                    tracing::warn!("send refused locally: {e}");
                    let denied = PermissionDenied {
                        r#type: Some(permission_denied::DenyType::TextTooLong as i32),
                        ..Default::default()
                    };
                    let _ = events.send(NetEvent::PermissionDenied(denied)).await;
                }
            }
        }
    };

    tracing::debug!("disconnected: {}", reason.as_deref().unwrap_or("clean disconnect"));
    carried.channel = own_channels.last();
    carried.listened = own_channels.listened();
    removed.unwrap_or(DisconnectCause::Lost(reason))
}

#[cfg(test)]
pub(in crate::net) mod tests {
    use mumble_client::handshake;
    use mumble_client::mumble_proto::tcp::BanList;

    use super::*;
    use crate::audio::levels::OutputVolume;
    use crate::net::access_rules::{RulesAnswer, RulesChange};
    use crate::net::bans::BanChange;
    use crate::net::channel_edit::{ChannelEdit, NewChannel};
    use crate::net::command::{ContentRequest, MuteChange};
    use crate::net::reconnect::{LastChannel, ListenedChannel};
    use crate::net::registered_users::RegistrationChange;
    use crate::net::start::SelfAudioState;
    use crate::net::voice::{TransmitMode, TransportStart, VoiceOptions};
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
