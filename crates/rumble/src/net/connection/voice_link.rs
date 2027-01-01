//! The voice of a running connection: what is recorded goes to the server, over UDP or the tunnel, and what comes from it
//! to the speakers.

use std::sync::Arc;

use mumble_client::connection::{Connection, SendError};
use mumble_client::handshake::HandshakeOutcome;
use mumble_client::message::SecretCryptSetup;
use mumble_client::mumble_proto::tcp::{Ping, UserState, VoiceTarget};
use mumble_client::tcp::MessageType;
use mumble_client::transport::VoiceRoute;
use mumble_client::voice::CryptSetupUpdate;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UdpSocket;
use tokio::time::Instant as ClockInstant;

use crate::audio::levels::{HeardAs, VoiceLevels};
use crate::audio::mixer::Mixer;
use crate::audio::position::{Game, Latest};
use crate::audio::tap::Tap;
use crate::net::connection_report::Latency;
use crate::net::event::NetEvent;
use crate::net::recorder::Recorder;
use crate::net::start::{AudioHandles, Carried};
use crate::net::voice::{self, Destination, Transport, TransportTransition, VoiceOptions, VoicePath, VoiceSetup, VoiceTransportState};
use crate::net::voice_targets::{Audience, VoiceTargets};

/// Added to the audio that waits in the two rings, for the latency of the devices, which no ring shows.
const DEVICE_IO_MARGIN_MS: f64 = 20.0;

/// How often the server hears about another game, in ticks: half a second, as in the official client.
const GAME_TICKS: u32 = 500 / crate::audio::FRAME_MS as u32;

/// The voice path of a connection with its socket and the sound card, and what was last told about it.
pub(super) struct VoiceLink<'a> {
    pub(super) socket: UdpSocket,
    pub(super) path: VoicePath,
    my_session: u32,
    events: &'a async_channel::Sender<NetEvent>,
    audio: AudioHandles,
    /// `None` without a sound card.
    mixer: Option<Mixer>,
    /// The next three are reused across ticks, so that a tick allocates nothing.
    playback_block: Vec<f32>,
    /// What was played, for the echo canceller.
    far_end_scratch: Vec<i16>,
    /// The packets one tick captured.
    outgoing: voice::OutgoingFrames,
    pub(super) ptt_down: bool,
    pub(super) self_deaf: bool,
    /// It forgets a session when the user leaves, since the server recycles session ids.
    pub(super) levels: VoiceLevels,
    targets: VoiceTargets,
    /// What the settings and the game say about positions.
    positions: Latest,
    /// The game that the server knows about.
    told_game: Option<Arc<Game>>,
    ticks_to_game: u32,
    /// The server needs the legacy voice format, which librumble does not send by design. The first refusal shows one
    /// notice and stops outgoing voice for this connection; receiving voice, chat and the roster keep working.
    outgoing_refused: bool,
    /// This server's key in the per-server memories.
    server: String,
    reported_transport: Option<VoiceTransportState>,
    /// The last limit and bitrate told.
    reported_limit: Option<(u32, u32)>,
    /// How the user was last told to be talking: only a change is an event.
    reported_talking: Option<HeardAs>,
    /// When the user was last reminded that they are muted.
    reminded_at: Option<ClockInstant>,
}

/// The least time between two reminders that the user is muted, as in the official client.
const REMINDER_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

impl<'a> VoiceLink<'a> {
    /// `None` if the connection is to have no voice, or if it could not start, which the interface is told.
    pub(super) async fn start(
        setup: Option<VoiceSetup>,
        outcome: &mut HandshakeOutcome,
        limit: Option<u32>,
        // Only read. It holds the recording, which one thread at a time can have, so a shared reference could not be kept
        // across an `.await`.
        carried: &mut Carried,
        audio: AudioHandles,
        events: &'a async_channel::Sender<NetEvent>,
    ) -> Option<Self> {
        // Taken out of `outcome`, so that the voice key is wiped when this function ends, on every path.
        let crypt_setup = outcome.crypt_setup.take();
        let setup = setup?;
        // A fact of the audio stream, read once here. `1` without a sound card: the voice path still starts, it just never
        // gets anything recorded.
        let capture_channels = audio
            .endpoints
            .as_ref()
            .map(|endpoints| endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner).capture_channels)
            .unwrap_or(1);
        let started = VoicePath::start(
            &setup,
            crypt_setup.as_ref(),
            outcome.server_version.as_ref(),
            carried.options.within_bandwidth(limit),
            audio.level_stats.clone(),
            capture_channels,
            &carried.transport,
        )
        .await;
        let (socket, mut path) = match started {
            Ok(started) => started,
            Err(e) => {
                let reason = e.to_string();
                tracing::warn!("voice path unavailable: {reason}");
                let _ = events.send(NetEvent::VoiceUnavailable { reason }).await;
                return None;
            }
        };

        // The voice path starts in the user's self-mute state (deafened implies muted, as in the official client) before
        // its first pump tick, and capture audio buffered while disconnected is dropped, so nothing recorded before this
        // connection (or while muted) is ever transmitted.
        path.set_self_mute(carried.self_audio.mute || carried.self_audio.deaf);
        path.set_push_to_mute(carried.held.push_to_mute);
        if carried.held.whisper {
            // The users have new sessions. What was meant for a few must not reach the channel until the key's audience
            // is known again.
            path.start_with_nobody();
        }
        let mixer = audio.endpoints.as_ref().map(|endpoints| {
            let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let dropped = crate::audio::capture::discard_buffered(&mut guard.capture, capture_channels);
            tracing::debug!(dropped, "stale capture samples dropped at voice start");
            Mixer::new(crate::audio::FRAME_SAMPLES)
        });

        let positions = Latest::new(audio.positional.clone());
        let mut link = Self {
            socket,
            path,
            my_session: outcome.session,
            events,
            audio,
            mixer,
            playback_block: Vec::new(),
            far_end_scratch: Vec::new(),
            outgoing: voice::OutgoingFrames::default(),
            ptt_down: carried.held.push_to_talk,
            self_deaf: carried.self_audio.deaf,
            levels: VoiceLevels::default(),
            targets: VoiceTargets::default(),
            positions,
            told_game: None,
            ticks_to_game: 0,
            outgoing_refused: false,
            server: carried.transport.server.clone(),
            reported_transport: None,
            reported_limit: None,
            reported_talking: None,
            reminded_at: None,
        };
        // The transport the connection starts with, reported once now and then on every change.
        link.report_transport(None).await;
        link.report_limit(&carried.options, limit).await;
        Some(link)
    }

    /// One tick, every `audio::FRAME_MS`: sends what was recorded and plays what came in. An error means that the TCP
    /// stream is broken.
    pub(super) async fn pump<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: &mut Connection<S>,
        options: &VoiceOptions,
        recorder: &mut Recorder,
        interface_is_behind: bool,
    ) -> Result<(), SendError> {
        self.tell_game(connection).await?;
        self.path.set_silenced_by_server(!recorder.i_am_heard());
        self.exchange_with_sound_card(options, recorder.tap());
        self.record_outgoing(recorder);
        self.send_outgoing(connection).await?;

        // Follows what is really transmitted, not the push-to-talk key: the two differ with voice activation.
        let now_talking = self.path.talking_as();
        if now_talking != self.reported_talking {
            self.reported_talking = now_talking;
            let _ = self.events.send(NetEvent::TalkingChanged { session: self.my_session, talking: now_talking }).await;
        }
        // Who is deafened does not take part now.
        let now = ClockInstant::now();
        let is_due = self.reminded_at.is_none_or(|last| now.duration_since(last) > REMINDER_PAUSE);
        if self.path.speaks_while_muted() && !self.self_deaf && is_due {
            self.reminded_at = Some(now);
            let _ = self.events.send(NetEvent::SpeakingWhileMuted).await;
        }
        // The jitter buffer collects these whether or not a render ran in this tick. They wait there while the interface
        // is behind.
        if !interface_is_behind {
            for (session, talking) in self.path.jitter_mut().take_talking_changes() {
                let _ = self.events.send(NetEvent::TalkingChanged { session, talking }).await;
            }
        }
        Ok(())
    }

    /// Takes over what the game says now. The server passes a position on to the users whose game says the same context.
    async fn tell_game<S: AsyncRead + AsyncWrite + Unpin>(&mut self, connection: &mut Connection<S>) -> Result<(), SendError> {
        self.positions.update();
        self.path.set_position(self.positions.figure());
        if self.ticks_to_game > 0 {
            self.ticks_to_game -= 1;
            return Ok(());
        }
        self.ticks_to_game = GAME_TICKS - 1;
        let game = self.positions.game();
        let Some(message) = message_about(self.told_game.as_deref(), game.as_deref()) else { return Ok(()) };
        self.told_game = game;
        connection.send_raw(MessageType::UserState, &message).await
    }

    /// Drains the capture ring into `outgoing` and refills the playback ring. Not `async`: the lock on the rings must not
    /// be held across an `.await`.
    ///
    /// The refill only happens if there is room for a full block: the ring's own fill level is the playback device's
    /// consumption clock, so skipping a render when the ring is full enough makes the refill rate converge on the device
    /// rate by itself (see the module docs of `net::voice` and `audio::playback`). While the echo test uses the rings, both
    /// halves stand down: one physical ring pair, one user at a time.
    ///
    /// A recording gets from `tap` what is heard.
    fn exchange_with_sound_card(&mut self, options: &VoiceOptions, tap: Option<&mut Tap>) {
        self.outgoing.clear();
        let Some(endpoints) = self.audio.endpoints.as_ref() else { return };
        let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.echo_test {
            self.path.stop_speaking(&mut self.outgoing);
            return;
        }
        self.path.drain_capture(&mut guard.capture, self.ptt_down, ClockInstant::now().into_std(), &mut self.outgoing);

        let Some(mixer) = self.mixer.as_mut() else { return };
        let playback_channels = guard.playback_channels;
        let block_len = playback_channels * crate::audio::FRAME_SAMPLES;
        if guard.playback.slots() < block_len {
            return;
        }
        let i_talk_first = options.lower_others_with_priority && self.path.is_transmitting() && self.levels.has_priority(self.my_session);
        self.levels.set_lowered_by_me(i_talk_first);
        self.levels.set_lower_listened(options.lower_listened_channels);
        self.levels.set_whispers_only_from_friends(options.whispers_only_from_friends);
        let now = ClockInstant::now().into_std();
        self.path.conceal_starved(crate::audio::FRAME_SAMPLES, now);
        self.path.jitter_mut().set_hearing(self.positions.hearing(playback_channels));
        let tap = tap.filter(|_| !self.self_deaf);
        mixer.render(self.path.jitter_mut(), now, &mut self.playback_block, playback_channels, &self.levels, self.audio.output.value(), tap);
        // Deafened: still rendered (so the jitter buffer keeps draining normally and remote speakers still correctly
        // report talking/not-talking), but the mixed audio is discarded instead of played.
        if self.self_deaf {
            return;
        }
        let _ = guard.playback.push_partial_slice(&self.playback_block);

        // The echo canceller gets exactly what was just pushed to the device, as the mono mix
        // (`Mixer::last_rendered_mono`'s doc explains why that tap point). Only when actually played: a discarded block
        // never reaches the speaker, so there is no echo of it to model.
        self.far_end_scratch.clear();
        self.far_end_scratch.extend(mixer.last_rendered_mono().iter().map(|&s| crate::audio::convert::saturate_to_i16(s)));
        self.path.process_render(&self.far_end_scratch);

        // `sonora` defines the delay as `(t_render - t_analyze) + (t_process - t_capture)`, approximated here by the audio
        // that waits in the two rings. Recomputed every tick: it drifts with device and scheduling jitter.
        self.path.set_echo_delay_ms((guard.buffered_ms() + DEVICE_IO_MARGIN_MS).round() as i32);
    }

    /// Gives a recording what the others are about to hear of the local user.
    fn record_outgoing(&self, recorder: &mut Recorder) {
        if self.outgoing_refused || !recorder.i_am_heard() {
            return;
        }
        let Some(tap) = recorder.tap() else { return };
        let now = ClockInstant::now().into_std();
        for (pcm, is_terminator) in self.outgoing.iter() {
            tap.keep_own(self.my_session, pcm, self.path.channels(), is_terminator, now);
        }
    }

    /// Sends the frames of this tick. librumble's transport policy decides the way for each one, and the frame is encoded
    /// for it, since the tunnel carries the plaintext packet. A dropped UDP datagram is never fatal; a failed tunnel write
    /// is, since a partial write corrupts the frame boundary for everything sent after it.
    async fn send_outgoing<S: AsyncRead + AsyncWrite + Unpin>(&mut self, connection: &mut Connection<S>) -> Result<(), SendError> {
        if self.outgoing_refused {
            self.outgoing.clear();
        }
        for (pcm, is_terminator) in self.outgoing.iter() {
            let route = self.path.route();
            let encoded = match route {
                VoiceRoute::Udp => self.path.encode_frame(pcm, is_terminator),
                VoiceRoute::Tunnel => self.path.encode_tunnel_frame(pcm, is_terminator),
            };
            let packet = match encoded {
                Ok(packet) => packet,
                Err(e) => {
                    if refuse_outgoing_voice(&e, &mut self.outgoing_refused, self.events).await {
                        break;
                    }
                    tracing::warn!("voice encode failed: {e}");
                    continue;
                }
            };
            if route == VoiceRoute::Udp {
                let _ = self.socket.send(packet).await;
                continue;
            }
            // Murmur silently drops tunnel payloads above 1024 bytes (ADR-0015 D-L9); the Opus cap
            // keeps every frame below it, so this only guards against a future regression.
            if packet.len() > voice::MAX_UDP_PACKET_SIZE {
                tracing::warn!(len = packet.len(), "tunnelled voice frame exceeds MAX_UDP_PACKET_SIZE, dropped");
                continue;
            }
            if let Err(e) = connection.send_udp_tunnel(packet).await {
                if e.is_fatal() {
                    return Err(e);
                }
                // A locally refused frame never reached the wire: drop it, as UDP would.
                tracing::warn!("tunnelled voice frame refused locally: {e}");
            }
        }
        Ok(())
    }

    /// Takes one voice packet, from the UDP socket or out of the tunnel, and asks for a new nonce if it has to.
    pub(super) async fn incoming<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: &mut Connection<S>,
        packet: &[u8],
        transport: Transport,
        udp_latency: &mut Latency,
    ) -> Result<(), SendError> {
        if handle_voice_incoming(&mut self.path, packet, transport, udp_latency) {
            connection.send_raw(MessageType::CryptSetup, &voice::build_resync_request()).await?;
        }
        Ok(())
    }

    /// Takes a new nonce from the server, or answers with ours when it asks (`Messages.cpp:1096-1098`).
    pub(super) async fn crypt_setup<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: &mut Connection<S>,
        crypt_setup: &SecretCryptSetup,
    ) -> Result<(), SendError> {
        match self.path.apply_crypt_setup_update(crypt_setup) {
            Ok(CryptSetupUpdate::UnexpectedShape) => {
                let reply = self.path.build_decrypt_iv_reply();
                connection.send_raw(MessageType::CryptSetup, &reply).await?;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("bad CryptSetup: {e}"),
        }
        Ok(())
    }

    /// Sends the voice pings the transport policy asks for: over UDP unless Force TCP is on, through the tunnel while the
    /// voice goes there.
    pub(super) async fn ping<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: &mut Connection<S>,
        timestamp: u64,
        udp_latency: &mut Latency,
    ) -> Result<(), SendError> {
        let plan = self.path.ping_plan();
        if plan.tunnel {
            send_tunnel_ping(connection, &mut self.path, timestamp).await?;
        }
        if plan.udp {
            udp_latency.sent(timestamp, ClockInstant::now());
            if let Err(e) = self.path.send_udp_ping(&self.socket, timestamp).await {
                tracing::warn!("voice ping failed: {e}");
            }
        }
        Ok(())
    }

    /// Feeds the transport policy with the server's count of our datagrams. A fallback sends one tunnelled ping at once,
    /// so that the server moves our incoming voice to TCP too (ADR-0052 D-10). `udp_known_broken` follows what was found.
    pub(super) async fn tcp_pong<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: &mut Connection<S>,
        ping: &Ping,
        timestamp: u64,
        udp_known_broken: &mut bool,
    ) -> Result<(), SendError> {
        let transition = self.path.on_tcp_pong(ping, ClockInstant::now());
        if matches!(transition, Some(TransportTransition::FellBack { .. })) && self.path.ping_plan().tunnel {
            send_tunnel_ping(connection, &mut self.path, timestamp).await?;
        }
        if let Some(broken) = transition.and_then(TransportTransition::memory_update) {
            *udp_known_broken = broken;
        }
        self.report_transport(transition).await;
        Ok(())
    }

    pub(super) async fn set_force_tcp<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: &mut Connection<S>,
        force_tcp: bool,
        timestamp: u64,
    ) -> Result<(), SendError> {
        let plan = self.path.set_force_tcp(force_tcp, ClockInstant::now());
        self.report_transport(None).await;
        if plan.tunnel {
            send_tunnel_ping(connection, &mut self.path, timestamp).await?;
        }
        Ok(())
    }

    /// Sends the voice to `audience` from now on; to nobody if the server could not be told who that is.
    pub(super) async fn set_audience<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        connection: &mut Connection<S>,
        audience: Option<Audience>,
    ) -> Result<(), SendError> {
        let (destination, message) = destination_for(audience, &mut self.targets);
        // The server hears about the target before the voice for it.
        let told = match message {
            Some(message) => connection.send_raw(MessageType::VoiceTarget, &message).await,
            None => Ok(()),
        };
        self.path.set_destination(if told.is_ok() { destination } else { Destination::Nobody });
        told
    }

    pub(super) async fn set_options(&mut self, options: &VoiceOptions, limit: Option<u32>) {
        self.path.update_options(options.within_bandwidth(limit));
        self.report_limit(options, limit).await;
    }

    /// The server's limit went from `before` to `limit`.
    pub(super) async fn limit_changed(&mut self, options: &VoiceOptions, before: Option<u32>, limit: Option<u32>) {
        let limited = options.within_bandwidth(limit);
        if limited != options.within_bandwidth(before) {
            self.path.update_options(limited);
        }
        self.report_limit(options, limit).await;
    }

    /// Only the voice of announced sessions plays. A priority speaker is one for whom the others are lowered.
    pub(super) fn user_announced(&mut self, user_state: &UserState) {
        let Some(session) = user_state.session else { return };
        self.path.add_known_session(session);
        if let Some(priority) = user_state.priority_speaker {
            self.levels.set_priority(session, priority);
        }
    }

    /// Drops the user's jitter buffer now instead of waiting for a terminator that never comes. The server hands the
    /// session to the next user who connects, who must not inherit the decoder's state or the local mute and volume.
    pub(super) fn user_removed(&mut self, session: u32) {
        self.path.forget_sender(session);
        self.levels.forget_session(session);
    }

    /// Tells once that the server's limit lowers the quality the user chose.
    async fn report_limit(&mut self, options: &VoiceOptions, limit: Option<u32>) {
        let limited = options.within_bandwidth(limit);
        let bitrate = limited.effective_bitrate_and_frame_ms().0.unsigned_abs();
        let now = limit.filter(|_| limited != *options).map(|limit| (limit, bitrate));
        if let Some((limit, bitrate)) = now.filter(|_| now != self.reported_limit) {
            let _ = self.events.send(NetEvent::VoiceLimited { limit, bitrate }).await;
        }
        self.reported_limit = now;
    }

    /// Sends `NetEvent::VoiceTransportChanged` for an automatic transition, or when the shown state (the policy's state
    /// and its "UDP confirmed" hint, `VoicePath::transport_state`) differs from the last one reported. Nothing at all for
    /// a legacy session, which has no state.
    async fn report_transport(&mut self, transition: Option<TransportTransition>) {
        let Some(state) = self.path.transport_state() else {
            return;
        };
        if transition.is_none() && self.reported_transport == Some(state) {
            return;
        }
        self.reported_transport = Some(state);
        match transition {
            Some(transition) => tracing::info!(?transition, ?state, "voice transport changed"),
            None => tracing::debug!(?state, "voice transport state"),
        }
        let _ = self.events.send(NetEvent::VoiceTransportChanged { server: self.server.clone(), state, transition }).await;
    }
}

/// Where the voice for `audience` goes, and what the server must be told first.
fn destination_for(audience: Option<Audience>, targets: &mut VoiceTargets) -> (Destination, Option<VoiceTarget>) {
    match audience {
        None => (Destination::Channel, None),
        Some(audience) if audience.is_empty() => (Destination::Nobody, None),
        Some(audience) => {
            let (number, message) = targets.number_for(&audience);
            (Destination::Audience { number, heard_as: audience.heard_as() }, message)
        }
    }
}

/// Sends one plaintext ping through the TCP tunnel (ADR-0052 D-10: Murmur drops it, but it moves this
/// client's incoming voice to TCP). Nothing is sent on a legacy session, which cannot encode it; a
/// locally refused send is logged and dropped. Only a fatal send error is returned.
async fn send_tunnel_ping<S: AsyncRead + AsyncWrite + Unpin>(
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
/// its jitter buffer (rendered by [`VoiceLink::pump`]) — this just logs. Returns whether the caller should
/// now send `voice::build_resync_request()` over the TCP control channel (librumble's `ResyncRule`, inside
/// `handle_incoming`).
fn handle_voice_incoming(path: &mut VoicePath, packet: &[u8], transport: Transport, udp_latency: &mut Latency) -> bool {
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
async fn refuse_outgoing_voice(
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

/// What the server has to hear when the game was `before` and is `now`: only what changed, empty without a game. Other users
/// never see it.
fn message_about(before: Option<&Game>, now: Option<&Game>) -> Option<UserState> {
    let context = |game: Option<&Game>| game.map(|game| game.context.clone()).unwrap_or_default();
    let identity = |game: Option<&Game>| game.map(|game| game.identity.clone()).unwrap_or_default();
    let message = UserState {
        plugin_context: Some(context(now)).filter(|now| *now != context(before)),
        plugin_identity: Some(identity(now)).filter(|now| *now != identity(before)),
        ..Default::default()
    };
    (message != UserState::default()).then_some(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::position::{OwnPlace, PositionalAudio, PositionalOptions};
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

    /// How often somebody is reminded who holds the push-to-talk key for twelve seconds.
    async fn reminders(self_audio: SelfAudioState, muted_by_server: bool) -> usize {
        use mumble_client::message::write_message;
        use mumble_client::mumble_proto::tcp::{CryptSetup, ServerSync, UserState};
        use mumble_client::tcp::MessageType;

        let (client_io, mut io) = tokio::io::duplex(64 * 1024);
        let (audio, mut microphone, _speakers) = crate::net::command_loop::tests::silent_audio();
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Authenticate
            let key = |byte: u8| Some(vec![byte; 16]);
            let crypt = CryptSetup { key: key(1), client_nonce: key(2), server_nonce: key(3) };
            write_message(&mut io, MessageType::CryptSetup, &crypt).await.unwrap();
            let me = UserState { session: Some(7), name: Some("Me".into()), mute: Some(muted_by_server), ..Default::default() };
            write_message(&mut io, MessageType::UserState, &me).await.unwrap();
            write_message(&mut io, MessageType::ServerSync, &ServerSync { session: Some(7), ..Default::default() }).await.unwrap();
            for _ in 0..600 {
                // Full while nobody takes anything.
                let _ = microphone.push_entire_slice(&[9_000; crate::audio::FRAME_SAMPLES]);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events, heard) = async_channel::unbounded();
        let (_commands, commands_rx) = test_connection_commands();
        let voice = Some(VoiceSetup { peer: "127.0.0.1:9".parse().unwrap() });
        let mut carried = Carried { self_audio, held: HeldKeys { push_to_talk: true, ..Default::default() }, ..test_carried() };
        carried.options.transmit_mode = TransmitMode::Ptt;
        drive_connection(connection, outcome, &events, commands_rx, voice, carried, audio).await;
        server.await.unwrap();
        std::iter::from_fn(|| heard.try_recv().ok()).filter(|event| *event == NetEvent::SpeakingWhileMuted).count()
    }

    #[tokio::test(start_paused = true)]
    async fn who_speaks_while_muted_is_reminded_every_five_seconds() {
        let muted = SelfAudioState { mute: true, ..Default::default() };
        assert_eq!(reminders(muted, false).await, 3);
        assert_eq!(reminders(SelfAudioState::default(), true).await, 3, "the server lets nobody hear them");
        assert_eq!(reminders(SelfAudioState::default(), false).await, 0);
        assert_eq!(reminders(SelfAudioState { deaf: true, ..muted }, false).await, 0);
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

    /// A connection to a server that repeats to all who records. Once the client says that it does, session 5 talks for
    /// 400 ms; then the user stops the recording if `stops`, and the server hangs up. Returns what the server was told.
    async fn recorded_connection(carried: &mut Carried, events: &async_channel::Sender<NetEvent>, start: Option<ConnectionCommand>, stops: bool) -> Vec<bool> {
        use mumble_client::codec::{Channels, Encoder, Preset};
        use mumble_client::message::{read_message, write_message, Message};
        use mumble_client::mumble_proto::tcp::{CryptSetup, ServerConfig, ServerSync, UserState};
        use mumble_client::mumble_proto::udp::{audio::Header, Audio};
        use mumble_client::tcp::MessageType;

        let (client_io, mut io) = tokio::io::duplex(64 * 1024);
        let (commands, commands_rx) = test_connection_commands();
        start.into_iter().for_each(|start| commands.try_send(start).unwrap());
        let user = commands.clone();
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Authenticate
            let key = |byte: u8| Some(vec![byte; 16]);
            let crypt = CryptSetup { key: key(1), client_nonce: key(2), server_nonce: key(3) };
            write_message(&mut io, MessageType::CryptSetup, &crypt).await.unwrap();
            for (session, name) in [(5, "Anna"), (7, "Me")] {
                let user = UserState { session: Some(session), name: Some(name.into()), ..Default::default() };
                write_message(&mut io, MessageType::UserState, &user).await.unwrap();
            }
            write_message(&mut io, MessageType::ServerSync, &ServerSync { session: Some(7), ..Default::default() }).await.unwrap();
            let config = ServerConfig { recording_allowed: Some(true), ..Default::default() };
            write_message(&mut io, MessageType::ServerConfig, &config).await.unwrap();
            let mut told = Vec::new();
            loop {
                let Message::UserState(state) = read_message(&mut io).await.unwrap() else { continue };
                let Some(recording) = state.recording else { continue };
                told.push(recording);
                write_message(&mut io, MessageType::UserState, &state).await.unwrap();
                if !recording {
                    return told;
                }
                let mut encoder = Encoder::new(Channels::Mono, crate::audio::SAMPLE_RATE, Preset::Voip).unwrap();
                // 500 Hz.
                let tone: Vec<i16> = (0..crate::audio::FRAME_SAMPLES).map(|at| if at / 48 % 2 == 0 { 8000 } else { -8000 }).collect();
                for frame in 0..20 {
                    let mut opus = vec![0; 960];
                    let length = encoder.encode_i16(&tone, &mut opus).unwrap();
                    opus.truncate(length);
                    let frame_number = frame * crate::audio::FRAME_NUMBER_STEP;
                    let audio = Audio { header: Some(Header::Context(0)), sender_session: 5, frame_number, opus_data: opus, ..Default::default() };
                    let payload = mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Audio(audio));
                    mumble_client::tcp::write_frame(&mut io, MessageType::UdpTunnel as u16, &payload).await.unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                if !stops {
                    return told;
                }
                user.send(ConnectionCommand::StopRecording).await.unwrap();
            }
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let voice = Some(VoiceSetup { peer: "127.0.0.1:9".parse().unwrap() });
        let (audio, _microphone, mut speakers) = crate::net::command_loop::tests::silent_audio();
        let listening = tokio::spawn(async move {
            loop {
                speakers.read_chunk(speakers.slots()).unwrap().commit_all();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
        super::super::drive_connection(connection, outcome, events, commands_rx, voice, carried, audio).await;
        listening.abort();
        tokio::time::timeout(std::time::Duration::from_secs(5), server).await.expect("the server heard all it waits for").unwrap()
    }

    #[tokio::test]
    async fn a_recording_is_announced_and_goes_on_after_a_lost_connection_until_it_is_stopped() {
        use crate::recording::{tests::TempFolder, Format, Layout, News, Plan};
        let temp = TempFolder::new();
        let (events, heard) = async_channel::unbounded();
        let mut carried = test_carried();
        carried.options.aec_enabled = false;
        carried.transport.force_tcp = true;
        let plan = Plan { layout: Layout::Mixed, format: Format::Wav, folder: temp.path().to_path_buf(), title: "Test".into() };
        let start = ConnectionCommand::StartRecording(plan);

        assert_eq!(recorded_connection(&mut carried, &events, Some(start), false).await, [true]);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(recorded_connection(&mut carried, &events, None, true).await, [true, false], "the new connection is told again");

        let mut news = Vec::new();
        while !matches!(news.last(), Some(News::Ended(_))) {
            if let NetEvent::Recording(event) = heard.recv().await.unwrap() {
                news.push(event);
            }
        }
        let [News::Started { .. }, News::Ended(outcome)] = &news[..] else { panic!("one recording: {news:?}") };
        assert_eq!(outcome.problem, None);
        let [file] = &temp.files()[..] else { panic!("one file: {:?}", temp.files()) };
        // After the header, 48 kHz with two channels: each piece is 100 ms.
        let samples: Vec<i16> = temp.read(file)[44..].as_chunks().0.iter().map(|sample| i16::from_le_bytes(*sample)).collect();
        let is_loud: Vec<bool> = samples.chunks(9600).map(|piece| piece.iter().any(|sample| sample.abs() > 1000)).collect();
        assert_eq!(is_loud.chunk_by(|a, b| a == b).filter(|run| run[0]).count(), 2, "the silence between is kept: {is_loud:?}");
    }

    #[test]
    fn the_server_hears_what_changed_about_the_game() {
        let game = |context: &str, identity: &str| Game { name: "Game".into(), context: context.into(), identity: identity.into() };
        let told = |before: Option<&Game>, now: Option<&Game>| {
            message_about(before, now).map(|message| (message.plugin_context.map(|context| String::from_utf8(context).unwrap()), message.plugin_identity))
        };
        let (one, other_map, no_context) = (game("a", "Zoe"), game("b", "Zoe"), game("", ""));
        assert_eq!(told(None, None), None);
        assert_eq!(told(None, Some(&one)), Some((Some("a".into()), Some("Zoe".into()))));
        assert_eq!(told(Some(&one), Some(&one)), None);
        assert_eq!(told(Some(&one), Some(&other_map)), Some((Some("b".into()), None)));
        assert_eq!(told(Some(&one), None), Some((Some(String::new()), Some(String::new()))));
        assert_eq!(told(None, Some(&no_context)), None);
    }

    /// The position goes along with the voice while a game is linked, and the server hears about the game, and that it ended.
    #[tokio::test(start_paused = true)]
    async fn the_position_is_sent_while_there_is_a_game() {
        let second = std::time::Duration::from_secs(1);
        let positional = PositionalAudio::default();
        positional.set_options(PositionalOptions { enabled: true, ..PositionalOptions::default() });
        let game = Game { name: "Game".into(), context: b"Game\0map".to_vec(), identity: "Zoe".into() };
        positional.set_link(Some((OwnPlace { figure: Some([1.0, 2.0, 3.0]), listener: None }, Arc::new(game))));
        let ends = {
            let positional = positional.clone();
            async move {
                tokio::time::sleep(3 * second).await;
                positional.set_link(None);
                std::future::pending::<()>().await;
            }
        };
        let rig = TransportRig { end: 6 * second, speech_at: vec![second, 4 * second], positional, ..Default::default() };
        let seen = tokio::select! {
            seen = run_transport_rig(rig) => seen,
            () = ends => unreachable!(),
        };
        assert_eq!(seen.games, [(Some(b"Game\0map".to_vec()), Some("Zoe".into())), (Some(Vec::new()), Some(String::new()))]);
        let kinds: Vec<_> = seen.positions.chunk_by(|a, b| a == b).map(|run| run[0].clone()).collect();
        assert_eq!(kinds, [vec![1.0, 2.0, 3.0], vec![]]);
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
        positional: PositionalAudio,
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
                positional: PositionalAudio::default(),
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
        /// The position in each packet over UDP.
        positions: Vec<Vec<f32>>,
        /// What the server heard about the game.
        games: Vec<(Option<Vec<u8>>, Option<String>)>,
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
                        Ok(UdpMessage::Audio(audio)) => {
                            seen.udp_audio.push(now);
                            seen.positions.push(audio.positional_data);
                        }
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
                    } else if frame.type_id == MessageType::UserState as u16 {
                        let length = u32::try_from(frame.payload.len()).unwrap();
                        let bytes = [&frame.type_id.to_be_bytes(), &length.to_be_bytes()[..], &frame.payload].concat();
                        let message = mumble_client::message::read_message(&mut &bytes[..]).await.unwrap();
                        let mumble_client::message::Message::UserState(state) = message else { panic!("not a user state") };
                        seen.games.push((state.plugin_context, state.plugin_identity));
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
            positional: rig.positional,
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
