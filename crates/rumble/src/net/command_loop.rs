//! The network thread's loop: starts and ends connections, watches servers, and runs the echo test.

use std::time::Instant;

use tracing::Instrument;

use crate::audio::loopback::{LoopbackController, LoopbackDspOptions, LoopbackOptions};
use crate::net::command::{ConnectionCommand, NetCommand};
use crate::net::connect::run_connection;
use crate::net::event::NetEvent;
use crate::net::reconnect::DisconnectCause;
use crate::net::recorder::Recorder;
use crate::net::server_trust::TrustDecision;
use crate::net::server_watch;
use crate::net::start::{AudioHandles, Carried, ConnectParams, StartChoices};
use crate::net::voice::{TransportStart, VoiceOptions};

/// Translates the live `VoiceOptions` into the `audio::`-only primitives `audio::loopback::
/// LoopbackController` needs (STEP 7.6, Bug 4 fix) — the one place that's allowed to know about both
/// `net::voice::VoiceOptions` and `audio::loopback::LoopbackDspOptions`, since `audio::loopback` itself
/// stays deliberately free of any `net::` dependency (see that module's own doc).
fn loopback_dsp_options(voice_options: &VoiceOptions) -> LoopbackDspOptions {
    LoopbackDspOptions {
        aec_enabled: voice_options.aec_enabled,
        noise: voice_options.noise,
        agc_enabled: voice_options.agc_enabled,
        agc_max_gain_db: voice_options.agc_max_gain_db,
        voice_activation_threshold: voice_options.voice_activation_threshold(),
    }
}

/// Runs on the dedicated Tokio runtime for the bridge's whole lifetime: processes one command at a
/// time, running at most one connection task concurrently. Starting a new `Connect` while one is
/// already active aborts the previous task without emitting a `ServerDisconnected` for it — `ui::
/// server_list` (STEP 8) always disconnects explicitly before connecting elsewhere, so this edge case
/// stays simple rather than needing its own event. Drains any `ConnectionCommand`s left over from a
/// previous connection before starting the new one, so e.g. a stale `MoveToChannel` from a just-aborted
/// connection can't leak into the next one.
///
/// STEP 7.2: also owns the self-loopback ("echo test") pump — deliberately here, not inside
/// `drive_connection`, since this function (unlike that one) runs for the app's whole lifetime
/// regardless of connection state and already holds `voice_endpoints`, the one thing
/// `audio::loopback::LoopbackController` needs. `loopback` is built lazily the first time it's needed
/// and dropped once loopback is disabled again — see `LoopbackController::new`'s doc for why that
/// rebuild is cheap.
pub(super) async fn command_loop(
    commands: async_channel::Receiver<NetCommand>,
    events: async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
    mut voice_options: VoiceOptions,
) {
    let mut active: Option<tokio::task::JoinHandle<()>> = None;
    let mut loopback_options = LoopbackOptions::default();
    let mut loopback: Option<LoopbackController> = None;

    // Same cadence as a connection's own `voice_pump_timer` — the loopback path is meant to
    // behave like an ordinary voice connection's pump tick, just without a connection.
    let mut loopback_pump_timer = tokio::time::interval(std::time::Duration::from_millis(crate::audio::FRAME_MS));
    loopback_pump_timer.tick().await;

    loop {
        tokio::select! {
            // The end of the connection first: `Disconnect` then finds a task only while there is something to end.
            biased;
            end = async { active.as_mut().expect("polled only while there is a task").await }, if active.is_some() => {
                active = None;
                if let Some(event) = unannounced_end(end) {
                    let _ = events.send(event).await;
                }
            }
            command = commands.recv() => {
                let Ok(command) = command else { break };
                match command {
                    NetCommand::Connect { params, choices } => {
                        let carried = first_choices(&params, voice_options, choices);
                        active = Some(spawn_connection((params, carried, None), active.take(), &connection_commands, events.clone(), audio.clone()));
                    }
                    NetCommand::AcceptCertificateAndConnect { decision, params, choices } => {
                        // Not persisted here: the attempt applies the decision in memory and saves it only
                        // after its TLS handshake has proven the server's key (see `TrustDecision`).
                        let carried = first_choices(&params, voice_options, choices);
                        let connection = (params, carried, Some(decision));
                        active = Some(spawn_connection(connection, active.take(), &connection_commands, events.clone(), audio.clone()));
                    }
                    NetCommand::Disconnect => {
                        if let Some(handle) = active.take() {
                            handle.abort();
                            let _ = events.send(NetEvent::ServerDisconnected { cause: DisconnectCause::ByUser, retry_in: None }).await;
                        }
                    }
                    // STEP 7.1: only remembered here, for whatever connection starts *next* — reaching
                    // the currently active one (if any) is `ConnectionCommand::UpdateVoiceOptions`'s
                    // job, sent separately by `NetworkBridge::set_voice_options` (this plain owned
                    // local has no sender into that other channel to relay it itself, see
                    // `NetCommand::UpdateVoiceOptions`'s doc).
                    NetCommand::UpdateVoiceOptions(options) => {
                        voice_options = options;
                        if let Some(controller) = loopback.as_mut() {
                            controller.update_dsp(loopback_dsp_options(&options));
                        }
                    }
                    NetCommand::WatchServers { servers, answers } => {
                        for server in servers {
                            tokio::spawn(server_watch::watch(server, answers.clone()));
                        }
                    }
                    NetCommand::SetLoopbackOptions(options) => {
                        if options.enabled && !loopback_options.enabled {
                            // Nobody waited for the timer until now: the ticks it missed must not come all at once.
                            loopback_pump_timer.reset();
                        }
                        loopback_options = options;
                        if !options.enabled {
                            loopback = None;
                        }
                        if let Some(endpoints) = audio.endpoints.as_ref() {
                            let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            if guard.echo_test && !options.enabled {
                                // Said to the echo test, not to the server.
                                let channels = guard.capture_channels;
                                crate::audio::capture::discard_buffered(&mut guard.capture, channels);
                            }
                            guard.echo_test = options.enabled;
                        }
                    }
                }
            }
            _ = loopback_pump_timer.tick(), if loopback_options.enabled && audio.endpoints.is_some() => {
                let endpoints = audio.endpoints.as_ref().unwrap();
                let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let playback_channels = guard.playback_channels;
                let capture_channels = guard.capture_channels;
                let controller = loopback.get_or_insert_with(|| {
                    LoopbackController::new(capture_channels, loopback_dsp_options(&voice_options), audio.level_stats.clone())
                });
                let crate::audio::VoiceEndpoints { capture, playback, .. } = &mut *guard;
                controller.tick(capture, playback, playback_channels, loopback_options, audio.output.value(), Instant::now());
            }
        }
    }
}

/// What the interface must hear about a connection task that ended: nothing, unless a panic kept the task from telling. It
/// is not started again by itself: its state is lost, and the same data from the server would probably end it the same way.
fn unannounced_end(end: Result<(), tokio::task::JoinError>) -> Option<NetEvent> {
    let error = end.err().filter(tokio::task::JoinError::is_panic)?;
    tracing::error!("the connection task panicked: {error}");
    let cause = DisconnectCause::LocalProblem("The connection ended because of an internal error.".to_string());
    Some(NetEvent::ServerDisconnected { cause, retry_in: None })
}

/// What the first connection to a server starts with: the current voice options, the stamped choices, and the
/// server's remembered UDP mark with its memory key.
pub(super) fn first_choices(params: &ConnectParams, options: VoiceOptions, choices: StartChoices) -> Carried {
    let StartChoices { self_audio, force_tcp, auto_reconnect, held } = choices;
    let transport = TransportStart { server: params.server_key(), force_tcp, udp_known_broken: params.udp_known_broken };
    Carried { options, self_audio, transport, auto_reconnect, channel: None, listened: Vec::new(), tokens: params.tokens.clone(), encryption: None, held, recorder: Recorder::default() }
}

/// Aborts whichever connection task `previous` names (if any) and its stale `ConnectionCommand`
/// backlog, then spawns a fresh one — the shared shape `NetCommand::Connect` and
/// `AcceptCertificateAndConnect` both need, factored out since it's identical either way.
fn spawn_connection(
    (params, carried, pending): (ConnectParams, Carried, Option<TrustDecision>),
    previous: Option<tokio::task::JoinHandle<()>>,
    connection_commands: &async_channel::Receiver<ConnectionCommand>,
    events: async_channel::Sender<NetEvent>,
    audio: AudioHandles,
) -> tokio::task::JoinHandle<()> {
    if let Some(handle) = previous {
        handle.abort();
    }
    while connection_commands.try_recv().is_ok() {}
    // Upstream PR #7342: every log line of this connection (setup, voice, disconnect) carries the
    // server it targets and, once TCP connects, the peer address actually reached (`run_connection`
    // records it). A `warn` span so the fields are there under the default `warn` filter too.
    let span = tracing::warn_span!("connection", server = %format!("{}:{}", params.host, params.port), peer = tracing::field::Empty);
    tokio::task::spawn(
        run_connection(params, carried, pending, events, connection_commands.clone(), audio).instrument(span),
    )
}

#[cfg(test)]
pub(in crate::net) mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::net::connection::tests::{no_audio, test_connection_commands};
    use crate::net::start::{HeldKeys, SelfAudioState};
    use crate::servers::AccessTokens;

    /// The two rings of a sound card that nobody reads or writes, in the shape `command_loop` gets them.
    pub(in crate::net) fn silent_audio() -> (AudioHandles, rtrb::Producer<i16>, rtrb::Consumer<f32>) {
        let (microphone, capture) = rtrb::RingBuffer::new(crate::audio::FRAME_SAMPLES * 8);
        let (playback, speakers) = rtrb::RingBuffer::new(crate::audio::FRAME_SAMPLES * 64);
        let endpoints = crate::audio::VoiceEndpoints { playback, playback_channels: 1, capture, capture_channels: 1, echo_test: false };
        let audio = AudioHandles { endpoints: Some(Arc::new(std::sync::Mutex::new(endpoints))), ..no_audio() };
        (audio, microphone, speakers)
    }

    #[tokio::test(start_paused = true)]
    async fn an_echo_test_starts_at_its_own_pace_and_leaves_nothing_recorded() {
        let (audio, mut microphone, speakers) = silent_audio();
        let endpoints = audio.endpoints.clone().unwrap();
        let echo_test = || endpoints.lock().unwrap().echo_test;
        let (commands, commands_rx) = async_channel::unbounded();
        let (events_tx, _events) = async_channel::unbounded();
        let (_connection_commands, connection_commands_rx) = test_connection_commands();
        let running = tokio::spawn(command_loop(commands_rx, events_tx, connection_commands_rx, audio, VoiceOptions::default()));
        let switch = |enabled| commands.try_send(NetCommand::SetLoopbackOptions(LoopbackOptions { enabled, ..Default::default() })).unwrap();

        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        switch(true);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(echo_test());
        assert_eq!(speakers.slots() / crate::audio::FRAME_SAMPLES, 2, "one block for each 20 ms that the test has run");

        microphone.push_entire_slice(&[7; 100]).unwrap();
        switch(false);
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        assert!(!echo_test());
        assert!(endpoints.lock().unwrap().capture.is_empty(), "a connection would send it");
        drop(commands);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn a_connection_that_ends_by_itself_is_told_once() {
        // Bound and never listening: the attempt is refused at once.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = socket.local_addr().unwrap().port();
        let params = ConnectParams { host: "127.0.0.1".into(), port, username: "u".into(), password: None, identity: None, udp_known_broken: false, tokens: AccessTokens::default() };
        let choices = StartChoices { self_audio: SelfAudioState::default(), force_tcp: false, auto_reconnect: false, held: HeldKeys::default() };

        let (commands, commands_rx) = async_channel::unbounded();
        let (events_tx, events) = async_channel::unbounded();
        let (_connection_commands, connection_commands_rx) = test_connection_commands();
        let running = tokio::spawn(command_loop(commands_rx, events_tx, connection_commands_rx, no_audio(), VoiceOptions::default()));
        commands.try_send(NetCommand::Connect { params, choices }).unwrap();
        let first = events.recv().await.unwrap();
        assert!(matches!(&first, NetEvent::ServerDisconnected { cause: DisconnectCause::Unreachable(_), retry_in: None }), "{first:?}");
        commands.try_send(NetCommand::Disconnect).unwrap();
        drop(commands);
        running.await.unwrap();
        assert!(events.is_empty(), "there was nothing left to disconnect: {:?}", events.try_recv());
    }

    #[tokio::test]
    async fn a_panicked_connection_is_reported_and_others_are_not() {
        let panicked = tokio::spawn(async { panic!("simulated") }).await;
        match unannounced_end(panicked) {
            Some(NetEvent::ServerDisconnected { cause: DisconnectCause::LocalProblem(_), retry_in: None }) => {}
            other => panic!("expected the disconnection, got {other:?}"),
        }
        assert_eq!(unannounced_end(tokio::spawn(async {}).await), None);
        let aborted = tokio::spawn(std::future::pending::<()>());
        aborted.abort();
        assert_eq!(unannounced_end(aborted.await), None);
    }
}
