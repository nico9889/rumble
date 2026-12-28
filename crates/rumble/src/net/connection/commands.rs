//! What the interface asks of the connection while it runs.

use mumble_client::connection::SendError;
use mumble_client::mumble_proto::tcp::{
    self, permission_denied, ChannelRemove, ChannelState, PermissionDenied, PermissionQuery, QueryUsers, RequestBlob, TextMessage, UserList, UserRemove, UserState,
};
use mumble_client::tcp::MessageType;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;

use super::RunningConnection;
use crate::net::command::{ConnectionCommand, StatsScope, UserContent};
use crate::net::connection_report::ConnectionReport;
use crate::net::event::NetEvent;
use crate::net::listening::listening_volume;
use crate::net::voice::VoicePath;
use crate::net::{PacketCount, Packets};

impl<S: AsyncRead + AsyncWrite + Unpin> RunningConnection<'_, S> {
    /// Carries out one command. An error ends the connection.
    pub(super) async fn command(&mut self, command: ConnectionCommand) -> Result<(), SendError> {
        self.carried.remember(&command);
        let Err(e) = self.carry_out(command).await else { return Ok(()) };
        if e.is_fatal() {
            return Err(e);
        }
        // A rejected send never reached the wire and the connection is intact: report it the way the server's own
        // `TextTooLong` denial is reported and carry on.
        tracing::warn!("send refused locally: {e}");
        let denied = PermissionDenied {
            r#type: Some(permission_denied::DenyType::TextTooLong as i32),
            ..Default::default()
        };
        let _ = self.events.send(NetEvent::PermissionDenied(denied)).await;
        Ok(())
    }

    /// Without a voice path, what concerns only the voice does nothing.
    async fn carry_out(&mut self, command: ConnectionCommand) -> Result<(), SendError> {
        match command {
            ConnectionCommand::SetAutoReconnect(_) | ConnectionCommand::ReconnectNow => Ok(()),
            ConnectionCommand::SetAccessTokens(tokens) => self.connection.send_access_tokens(tokens.as_slice()).await,
            ConnectionCommand::DescribeConnection(answer) => {
                // Nobody waits for it any more if this fails.
                let _ = answer.try_send(self.report());
                Ok(())
            }
            ConnectionCommand::AddChannel(channel) => self.connection.send_raw(MessageType::ChannelState, &channel.into_message()).await,
            ConnectionCommand::EditChannel { channel_id, edit } => {
                self.connection.send_raw(MessageType::ChannelState, &edit.into_message(channel_id)).await
            }
            ConnectionCommand::RemoveChannel(channel_id) => {
                self.connection.send_raw(MessageType::ChannelRemove, &ChannelRemove { channel_id }).await
            }
            ConnectionCommand::LinkChannels { channel_id, other } => {
                let state = ChannelState { channel_id: Some(channel_id), links_add: vec![other], ..Default::default() };
                self.connection.send_raw(MessageType::ChannelState, &state).await
            }
            ConnectionCommand::UnlinkChannels { channel_id, others } => {
                let state = ChannelState { channel_id: Some(channel_id), links_remove: others, ..Default::default() };
                self.connection.send_raw(MessageType::ChannelState, &state).await
            }
            ConnectionCommand::StartRecording(plan) => {
                let announcement = self.carried.recorder.start(plan, Instant::now(), self.events);
                self.announce_recording(announcement).await
            }
            // The recorder stopped when the command was remembered, so nothing is taken after this.
            ConnectionCommand::StopRecording => self.announce_recording(Some(false)).await,
            ConnectionCommand::MoveToChannel(channel_id) => {
                let user_state =
                    UserState { session: Some(self.my_session), channel_id: Some(channel_id), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SetSelfMute(mute) => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.path.set_self_mute(mute);
                }
                let user_state = UserState { session: Some(self.my_session), self_mute: Some(mute), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SetSelfDeaf(deaf) => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.self_deaf = deaf;
                }
                let user_state = UserState { session: Some(self.my_session), self_deaf: Some(deaf), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SendTextMessage { channel_id, html } => {
                let text_message = TextMessage { channel_id: vec![channel_id], message: html, ..Default::default() };
                self.connection.send_text_message(&text_message).await
            }
            ConnectionCommand::SetPushToTalk(down) => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.ptt_down = down;
                }
                Ok(())
            }
            ConnectionCommand::SetPushToMute(held) => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.path.set_push_to_mute(held);
                }
                Ok(())
            }
            ConnectionCommand::SetAudience(audience) => match self.voice.as_mut() {
                Some(voice) => voice.set_audience(&mut self.connection, audience).await,
                None => Ok(()),
            },
            ConnectionCommand::UpdateVoiceOptions(options) => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.set_options(&options, self.server_facts.max_bandwidth()).await;
                }
                Ok(())
            }
            ConnectionCommand::KickUser { session, reason } => {
                let user_remove = UserRemove { session, reason: Some(reason), ban: Some(false), ..Default::default() };
                self.connection.send_raw(MessageType::UserRemove, &user_remove).await
            }
            ConnectionCommand::MoveUserToChannel { session, channel_id } => {
                let user_state = UserState { session: Some(session), channel_id: Some(channel_id), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::BanUser { session, reason } => {
                let user_remove = UserRemove { session, reason: Some(reason), ban: Some(true), ..Default::default() };
                self.connection.send_raw(MessageType::UserRemove, &user_remove).await
            }
            ConnectionCommand::RequestBanList => self.connection.send_raw(MessageType::BanList, &self.ban_questions.ask()).await,
            ConnectionCommand::ChangeBans(change) => {
                self.ban_questions.change(change);
                self.connection.send_raw(MessageType::BanList, &self.ban_questions.ask()).await
            }
            ConnectionCommand::RequestAccessRules(channel_id) => self.connection.send_raw(MessageType::Acl, &self.rules_questions.ask(channel_id)).await,
            ConnectionCommand::ChangeAccessRules { channel_id, change } => {
                self.connection.send_raw(MessageType::Acl, &self.rules_questions.change(channel_id, change)).await
            }
            ConnectionCommand::FindRegisteredUser(name) => {
                self.connection.send_raw(MessageType::QueryUsers, &QueryUsers { names: vec![name], ..Default::default() }).await
            }
            // An empty list is the question.
            ConnectionCommand::RequestRegisteredUsers => self.connection.send_raw(MessageType::UserList, &UserList::default()).await,
            ConnectionCommand::ChangeRegistration(change) => {
                let sent = self.connection.send_raw(MessageType::UserList, &UserList::from(change)).await;
                // The server does not say what it made of the change.
                if sent.is_ok() { self.connection.send_raw(MessageType::UserList, &UserList::default()).await } else { sent }
            }
            ConnectionCommand::RegisterUser(session) => {
                let user_state = UserState { session: Some(session), user_id: Some(0), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::RemoveContent { session, content } => {
                let mut user_state = UserState { session: Some(session), ..Default::default() };
                match content {
                    UserContent::Comment => user_state.comment = Some(String::new()),
                    UserContent::Avatar => user_state.texture = Some(Vec::new()),
                }
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::QueryPermissions(channel_id) => {
                let query = PermissionQuery { channel_id: Some(channel_id), ..Default::default() };
                self.connection.send_raw(MessageType::PermissionQuery, &query).await
            }
            ConnectionCommand::SetMyAvatar(image) => {
                let user_state = UserState { session: Some(self.my_session), texture: Some(image), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SetMyComment(html) => {
                let user_state = UserState { session: Some(self.my_session), comment: Some(html), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::RegisterMyself => {
                // Any number means "register"; the server chooses the real one. Zero as in the official client.
                let user_state = UserState { session: Some(self.my_session), user_id: Some(0), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::RequestContent(request) => {
                self.connection.send_raw(MessageType::RequestBlob, &RequestBlob::from(request)).await
            }
            ConnectionCommand::RequestUserStats { session, scope } => {
                let stats_only = (scope == StatsScope::Counters).then_some(true);
                let request = tcp::UserStats { session: Some(session), stats_only, ..Default::default() };
                self.connection.send_raw(MessageType::UserStats, &request).await
            }
            ConnectionCommand::SetUserMute { session, change } => {
                let (mute, suppress) = change.wire_fields();
                let user_state = UserState { session: Some(session), mute, suppress, ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SetUserDeaf { session, deafened } => {
                let user_state = UserState { session: Some(session), deaf: Some(deafened), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SetPrioritySpeaker { session, enabled } => {
                let user_state = UserState { session: Some(session), priority_speaker: Some(enabled), ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::ToggleChannelListening { channel_id, listening } => {
                let user_state = if listening {
                    UserState { session: Some(self.my_session), listening_channel_add: vec![channel_id], ..Default::default() }
                } else {
                    UserState { session: Some(self.my_session), listening_channel_remove: vec![channel_id], ..Default::default() }
                };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SetListeningVolume { channel_id, volume } => {
                let adjustment = vec![listening_volume(channel_id, volume)];
                let user_state = UserState { session: Some(self.my_session), listening_volume_adjustment: adjustment, ..Default::default() };
                self.connection.send_raw(MessageType::UserState, &user_state).await
            }
            ConnectionCommand::SendPrivateMessage { sessions, html } => {
                let text_message = TextMessage { session: sessions, message: html, ..Default::default() };
                self.connection.send_text_message(&text_message).await
            }
            ConnectionCommand::SendChannelMessage { channel_id, html, recursive } => {
                let text_message = if recursive {
                    TextMessage { tree_id: vec![channel_id], message: html, ..Default::default() }
                } else {
                    TextMessage { channel_id: vec![channel_id], message: html, ..Default::default() }
                };
                self.connection.send_text_message(&text_message).await
            }
            ConnectionCommand::SetLocalMute { session, muted } => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.levels.set_mute(session, muted);
                }
                Ok(())
            }
            ConnectionCommand::SetFriend { session, friend } => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.levels.set_friend(session, friend);
                }
                Ok(())
            }
            ConnectionCommand::SetLocalVolume { session, volume } => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.levels.set_volume(session, volume);
                }
                Ok(())
            }
            ConnectionCommand::SetForceTcp(force_tcp) => match self.voice.as_mut() {
                Some(voice) => voice.set_force_tcp(&mut self.connection, force_tcp, self.pings.timestamp).await,
                None => Ok(()),
            },
        }
    }

    fn report(&self) -> ConnectionReport {
        let path = self.voice.as_ref().map(|voice| &voice.path);
        let received = path.map(VoicePath::ping_stats).unwrap_or_default();
        ConnectionReport {
            address: self.peer,
            voice_bandwidth: path.map(|_| self.carried.options.within_bandwidth(self.server_facts.max_bandwidth()).network_bandwidth()),
            transport: path.and_then(VoicePath::transport_state),
            udp: self.pings.udp.ping(),
            tcp: self.pings.tcp.ping(),
            packets: Packets {
                from_client: self.pings.received_by_server,
                to_client: PacketCount { good: received.good, late: received.late, lost: received.lost },
            },
            encryption: self.carried.encryption.clone(),
            ..self.server_facts.report()
        }
    }
}

#[cfg(test)]
mod tests {
    use mumble_client::connection::Connection;
    use mumble_client::message::Message;

    use super::*;
    use crate::audio::levels::OutputVolume;
    use crate::net::channel_edit::{ChannelEdit, NewChannel};
    use crate::net::command::MuteChange;
    use crate::net::connection::tests::{disconnected, drive_connection, exchange, no_audio, test_client_info, test_connection_commands, test_credentials};
    use crate::net::reconnect::DisconnectCause;
    use crate::net::start::{AudioHandles, Carried};
    use crate::net::voice::{TransmitMode, VoiceOptions, VoiceSetup, VoiceTransportState};
    use crate::servers::AccessTokens;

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
        let running = crate::net::connection::drive_connection(connection, outcome, &events_tx, commands_rx, None, &mut carried, no_audio());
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
    /// hang the connection — proves the wiring in `RunningConnection::carry_out`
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
}
