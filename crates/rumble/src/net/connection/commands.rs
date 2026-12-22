//! What the interface asks of the connection while it runs.

use mumble_client::connection::SendError;
use mumble_client::mumble_proto::tcp::{
    self, permission_denied, ChannelRemove, ChannelState, PermissionDenied, PermissionQuery, QueryUsers, RequestBlob, TextMessage, UserList, UserRemove, UserState,
};
use mumble_client::tcp::MessageType;
use tokio::io::{AsyncRead, AsyncWrite};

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
