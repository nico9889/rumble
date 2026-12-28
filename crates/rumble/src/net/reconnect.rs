//! Why a connection ended, and getting a lost one back (STEP 9.21, `planning/WP-R08-connecting.md`).
//!
//! Only a connection that was up is made again: an attempt the user started and that failed is reported and
//! left to the user. The delays are librumble's `Backoff`; they keep the number of attempts below what the official
//! server bans an address for (10 in 120 seconds).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::time::Duration;

use mumble_client::backoff::Backoff;
use mumble_client::handshake::RejectKind;
use mumble_client::mumble_proto::tcp::{ChannelState, UserState};
use tokio::time::Instant;

use crate::net::command::ConnectionCommand;
use crate::net::event::NetEvent;
use crate::net::listening::{apply_listening, listening_volume};
use crate::net::start::{Carried, ConnectParams};

/// Why a connection ended, or an attempt to make one failed.
#[derive(Debug, Clone, PartialEq)]
pub enum DisconnectCause {
    /// The user disconnected, cancelled, or stopped the reconnection.
    ByUser,
    /// The user was kicked or banned. The server's reason comes with [`NetEvent::UserRemove`].
    Removed { ban: bool },
    /// The connection was up and dropped. No text when the server closed it properly.
    Lost(Option<String>),
    /// The server could not be reached, or did not complete the connection. May work later.
    Unreachable(String),
    /// Something on this computer prevents the attempt, such as an unreadable certificate store.
    LocalProblem(String),
    /// The server answered and said no. `retry` is the refused attempt, to be corrected and made again.
    Refused { kind: RejectKind, text: String, retry: Box<ConnectParams> },
}

impl DisconnectCause {
    /// The cause as a sentence for the user; `None` when the user asked for it.
    pub fn text(&self) -> Option<String> {
        match self {
            Self::ByUser => None,
            Self::Removed { ban: true } => Some("You were banned from the server.".to_string()),
            Self::Removed { ban: false } => Some("You were kicked from the server.".to_string()),
            Self::Lost(None) => Some("The server closed the connection.".to_string()),
            Self::Lost(Some(text)) | Self::Unreachable(text) | Self::LocalProblem(text) | Self::Refused { text, .. } => Some(text.clone()),
        }
    }

    /// Whether the same attempt may succeed later without anyone changing anything. "Name in use" may: while
    /// reconnecting, the name can still belong to the connection that dropped.
    fn may_pass(&self) -> bool {
        match self {
            Self::Lost(_) | Self::Unreachable(_) => true,
            Self::Refused { kind, .. } => !kind.is_configuration(),
            Self::ByUser | Self::Removed { .. } | Self::LocalProblem(_) => false,
        }
    }
}

/// How one attempt ended.
#[derive(Debug)]
pub(super) enum Attempt {
    /// The connection was never up.
    Failed(DisconnectCause),
    /// The connection was up for `uptime`.
    Ended { cause: DisconnectCause, uptime: Duration },
    /// The user must decide about the server's certificate; the event that asks was already sent.
    AwaitingTrust,
}

/// Runs `attempt`, and runs it again for as long as the connection was up once, may come back, and the user
/// wants it. `carried` passes from one attempt to the next; by value, because a future that borrows it cannot be shown
/// to be `Send` here.
pub(super) async fn keep_connected<F>(
    mut carried: Carried,
    events: &async_channel::Sender<NetEvent>,
    commands: &async_channel::Receiver<ConnectionCommand>,
    mut attempt: impl FnMut(Carried) -> F,
) where
    F: Future<Output = (Carried, Attempt)>,
{
    let mut backoff = Backoff::default();
    let mut was_up = false;
    loop {
        let ended;
        (carried, ended) = attempt(carried).await;
        let cause = match ended {
            Attempt::AwaitingTrust => return,
            Attempt::Failed(cause) => cause,
            Attempt::Ended { cause, uptime } => {
                was_up = true;
                backoff.connection_ended(uptime);
                cause
            }
        };
        if !(was_up && carried.auto_reconnect && cause.may_pass()) {
            let _ = events.send(NetEvent::ServerDisconnected { cause, retry_in: None }).await;
            return;
        }
        let delay = backoff.next_delay();
        tracing::info!(?cause, ?delay, "connection lost, trying again");
        let _ = events.send(NetEvent::ServerDisconnected { cause, retry_in: Some(delay) }).await;
        if wait(delay, &mut carried, commands).await == Next::GiveUp {
            let _ = events.send(NetEvent::ServerDisconnected { cause: DisconnectCause::ByUser, retry_in: None }).await;
            return;
        }
        let _ = events.send(NetEvent::Reconnecting).await;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Attempt,
    GiveUp,
}

/// Waits for the next attempt. Choices made meanwhile (mute, Force TCP and the like) are kept for it; commands for
/// the connection that no longer exists are dropped.
async fn wait(delay: Duration, carried: &mut Carried, commands: &async_channel::Receiver<ConnectionCommand>) -> Next {
    let deadline = Instant::now() + delay;
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => return Next::Attempt,
            command = commands.recv() => match command {
                Ok(ConnectionCommand::ReconnectNow) => return Next::Attempt,
                Ok(command) => {
                    carried.remember(&command);
                    if !carried.auto_reconnect {
                        return Next::GiveUp;
                    }
                }
                // The bridge is gone.
                Err(_) => return Next::GiveUp,
            },
        }
    }
}

/// The channel the user was in when the connection dropped. The name guards against a server that gave the id to
/// another channel meanwhile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LastChannel {
    pub(super) id: u32,
    pub(super) name: String,
}

/// A channel the user listened to when the connection dropped, with its volume.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ListenedChannel {
    pub(super) channel: LastChannel,
    pub(super) volume: f32,
}

/// Follows which channels the local user is in and listens to, as far as going back there needs it.
#[derive(Debug, Default)]
pub(super) struct OwnChannels {
    channels: HashMap<u32, ChannelFacts>,
    /// The root until the server says otherwise, as in the protocol.
    current: u32,
    /// With the volume of each.
    listening: BTreeMap<u32, f32>,
}

#[derive(Debug, Default)]
struct ChannelFacts {
    name: String,
    closed: bool,
}

impl OwnChannels {
    pub(super) fn channel_state(&mut self, state: &ChannelState) {
        let Some(id) = state.channel_id else { return };
        let facts = self.channels.entry(id).or_default();
        if let Some(name) = &state.name {
            facts.name.clone_from(name);
        }
        if let Some(can_enter) = state.can_enter {
            facts.closed = !can_enter;
        }
    }

    pub(super) fn channel_removed(&mut self, id: u32) {
        self.channels.remove(&id);
        self.listening.remove(&id);
    }

    /// Takes over a change of the local user.
    pub(super) fn user_state(&mut self, state: &UserState) {
        if let Some(id) = state.channel_id {
            self.current = id;
        }
        apply_listening(&mut self.listening, state);
    }

    /// Whether to ask the server for `last`: it is still there, open to the user, and not where they already are.
    pub(super) fn should_return_to(&self, last: &LastChannel) -> bool {
        last.id != self.current && self.channels.get(&last.id).is_some_and(|channel| channel.name == last.name && !channel.closed)
    }

    pub(super) fn last(&self) -> Option<LastChannel> {
        self.named(self.current)
    }

    /// The channels the user listens to, for the next connection.
    pub(super) fn listened(&self) -> Vec<ListenedChannel> {
        let listened = self.listening.iter().filter_map(|(&id, &volume)| Some(ListenedChannel { channel: self.named(id)?, volume }));
        listened.collect()
    }

    /// What to ask the server to listen again to `last`, `None` if there is nothing to ask. A server remembers the
    /// channels of registered users by itself; what it says about those stays.
    pub(super) fn listen_again(&self, last: &[ListenedChannel]) -> Option<UserState> {
        let missing = last.iter().filter(|listened| {
            let LastChannel { id, name } = &listened.channel;
            !self.listening.contains_key(id) && self.channels.get(id).is_some_and(|channel| channel.name == *name)
        });
        let mut state = UserState::default();
        for ListenedChannel { channel, volume } in missing {
            state.listening_channel_add.push(channel.id);
            if *volume != 1.0 {
                state.listening_volume_adjustment.push(listening_volume(channel.id, *volume));
            }
        }
        (!state.listening_channel_add.is_empty()).then_some(state)
    }

    fn named(&self, id: u32) -> Option<LastChannel> {
        Some(LastChannel { id, name: self.channels.get(&id)?.name.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(3600);

    fn lost(uptime: Duration) -> Attempt {
        Attempt::Ended { cause: DisconnectCause::Lost(None), uptime }
    }

    fn refused(kind: RejectKind) -> Attempt {
        let retry = ConnectParams { host: "h".into(), port: 1, username: "u".into(), password: None, identity: None, udp_known_broken: false, tokens: Default::default() };
        Attempt::Failed(DisconnectCause::Refused { kind, text: String::new(), retry: Box::new(retry) })
    }

    struct Run {
        /// What the UI hears: `Some` with whether another attempt follows, `None` when that attempt starts.
        events: Vec<Option<bool>>,
        delays: Vec<Duration>,
        causes: Vec<DisconnectCause>,
        carried: Vec<Carried>,
    }

    /// Runs the attempts of `script` in order; an attempt beyond them panics. `commands` arrive during the first wait.
    async fn run(carried: Carried, script: Vec<Attempt>, commands: Vec<ConnectionCommand>) -> Run {
        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        for command in commands {
            commands_tx.try_send(command).unwrap();
        }
        let mut script = script.into_iter();
        let mut seen = Vec::new();
        keep_connected(carried, &events_tx, &commands_rx, |carried| {
            seen.push(carried.without_recorder());
            let attempt = script.next().expect("no further attempt");
            async move { (carried, attempt) }
        })
        .await;
        assert_eq!(script.len(), 0, "attempts left over");
        let mut run = Run { events: Vec::new(), delays: Vec::new(), causes: Vec::new(), carried: seen };
        while let Ok(event) = events_rx.try_recv() {
            match event {
                NetEvent::ServerDisconnected { cause, retry_in } => {
                    run.events.push(Some(retry_in.is_some()));
                    run.delays.extend(retry_in);
                    run.causes.push(cause);
                }
                NetEvent::Reconnecting => run.events.push(None),
                other => panic!("unexpected {other:?}"),
            }
        }
        run
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_connection_is_made_again_until_the_server_says_no() {
        let started = Instant::now();
        let unreachable = || Attempt::Failed(DisconnectCause::Unreachable("no route".into()));
        let script = vec![lost(LONG), unreachable(), refused(RejectKind::UsernameInUse), lost(LONG), refused(RejectKind::WrongServerPassword)];
        let run = run(Carried::test(), script, Vec::new()).await;
        let again = [Some(true), None];
        assert_eq!(run.events, [again, again, again, again, [Some(false), None]].concat()[..9]);
        assert!(matches!(run.causes.last(), Some(DisconnectCause::Refused { kind: RejectKind::WrongServerPassword, .. })));
        assert_eq!(started.elapsed().as_secs(), run.delays.iter().sum::<Duration>().as_secs(), "it waits as long as it says");
        assert!(run.delays[2] > run.delays[0], "the delays grow: {:?}", run.delays);
        assert!(run.delays[3] <= Duration::from_secs(1), "and start over after a connection that lasted: {:?}", run.delays);
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_hangs_up_at_once_is_not_hammered() {
        let script = (0..40).map(|_| lost(Duration::ZERO)).chain([Attempt::AwaitingTrust]).collect();
        let run = run(Carried::test(), script, Vec::new()).await;
        let starts: Vec<Duration> = run.delays.iter().scan(Duration::ZERO, |at, delay| { *at += *delay; Some(*at) }).collect();
        for from in &starts {
            let within = starts.iter().filter(|at| *at >= from && **at < *from + Duration::from_secs(120)).count();
            assert!(within <= 9, "{within} attempts in 120 s");
        }
    }

    #[test]
    fn a_new_connection_listens_again_to_what_the_server_does_not_remember() {
        let channels = |names: &[(u32, &str)]| {
            let mut own = OwnChannels::default();
            for (id, name) in names {
                own.channel_state(&ChannelState { channel_id: Some(*id), name: Some((*name).into()), ..Default::default() });
            }
            own
        };
        let mut before = channels(&[(1, "Music"), (2, "Staff"), (3, "Games"), (4, "News"), (5, "Gone")]);
        before.user_state(&UserState {
            listening_channel_add: vec![1, 2, 3, 4, 5],
            listening_volume_adjustment: vec![listening_volume(1, 0.5), listening_volume(4, 0.25)],
            ..Default::default()
        });
        before.channel_removed(5);
        let listened = before.listened();
        assert_eq!(listened.len(), 4);

        let mut after = channels(&[(1, "Music"), (2, "Staff"), (3, "Renamed"), (4, "News")]);
        after.user_state(&UserState { listening_channel_add: vec![4], ..Default::default() });
        let asked = after.listen_again(&listened).expect("two channels are missing");
        assert_eq!(asked.listening_channel_add, [1, 2], "not the renamed one, nor the one the server remembers");
        assert_eq!(asked.listening_volume_adjustment, [listening_volume(1, 0.5)], "only what differs");

        after.user_state(&asked);
        assert_eq!(after.listen_again(&listened), None);
    }

    #[tokio::test(start_paused = true)]
    async fn some_ends_are_final() {
        let mut switched_off = Carried::test();
        switched_off.auto_reconnect = false;
        for (carried, attempt) in [
            (Carried::test(), Attempt::Failed(DisconnectCause::Unreachable("never was up".into()))),
            (Carried::test(), refused(RejectKind::UsernameInUse)),
            (Carried::test(), Attempt::Ended { cause: DisconnectCause::Removed { ban: false }, uptime: LONG }),
            (switched_off, lost(LONG)),
        ] {
            assert_eq!(run(carried, vec![attempt], Vec::new()).await.events, [Some(false)]);
        }
        assert!(run(Carried::test(), vec![Attempt::AwaitingTrust], Vec::new()).await.events.is_empty(), "the certificate prompt is open");
    }

    #[tokio::test(start_paused = true)]
    async fn commands_while_waiting() {
        let started = Instant::now();
        let commands = vec![ConnectionCommand::MoveToChannel(3), ConnectionCommand::SetSelfMute(true), ConnectionCommand::ReconnectNow];
        let now = run(Carried::test(), vec![lost(LONG), Attempt::AwaitingTrust], commands).await;
        assert_eq!(now.events, [Some(true), None]);
        assert_eq!(started.elapsed(), Duration::ZERO, "\"Reconnect now\" does not wait");
        assert!(now.carried[1].self_audio.mute, "a mute meanwhile holds for the next connection");

        let off = run(Carried::test(), vec![lost(LONG)], vec![ConnectionCommand::SetAutoReconnect(false)]).await;
        assert_eq!(off.causes.last(), Some(&DisconnectCause::ByUser), "switching the setting off stops it");
    }
}
