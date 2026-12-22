//! What the server says while the connection runs.

use mumble_client::connection::SendError;
use mumble_client::message::Message;
use mumble_client::mumble_proto::tcp::{Acl, BanList, Ping, ServerConfig, UserRemove, UserState};
use mumble_client::permissions::Permissions;
use mumble_client::tcp::MessageType;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant as ClockInstant;

use super::RunningConnection;
use crate::net::bans::BanAnswer;
use crate::net::event::NetEvent;
use crate::net::reconnect::DisconnectCause;
use crate::net::registered_users::RegisteredUser;
use crate::net::user_stats::UserStats;
use crate::net::voice::Transport;
use crate::net::PacketCount;

impl<S: AsyncRead + AsyncWrite + Unpin> RunningConnection<'_, S> {
    /// Handles one message from the server. An error of an answer that has to be sent ends the connection.
    pub(super) async fn message(&mut self, message: Message) -> Result<(), SendError> {
        match message {
            Message::ChannelState(channel_state) => {
                self.own_channels.channel_state(&channel_state);
                let _ = self.events.send(NetEvent::ChannelState(channel_state)).await;
            }
            Message::ChannelRemove(channel_remove) => {
                self.own_channels.channel_removed(channel_remove.channel_id);
                let _ = self.events.send(NetEvent::ChannelRemove(channel_remove)).await;
            }
            Message::UserState(user_state) => self.user_announced(user_state).await,
            Message::UserRemove(user_remove) => self.user_removed(user_remove).await,
            Message::PermissionQuery(answer) => {
                // One message can carry both: "forget everything", then the channel asked about last.
                if answer.flush() {
                    let _ = self.events.send(NetEvent::PermissionsDropped).await;
                }
                if let (Some(channel_id), Some(bits)) = (answer.channel_id, answer.permissions) {
                    let permissions = Permissions::from_bits(bits);
                    let _ = self.events.send(NetEvent::PermissionsGranted { channel_id, permissions }).await;
                }
            }
            Message::BanList(present) => self.bans_answered(present).await?,
            Message::Acl(present) => self.rules_answered(present).await?,
            Message::QueryUsers(answer) => {
                let names = answer.ids.into_iter().zip(answer.names).collect();
                let _ = self.events.send(NetEvent::RegisteredNames(names)).await;
            }
            Message::UserList(list) => {
                let users = list.users.into_iter().map(RegisteredUser::from).collect();
                let _ = self.events.send(NetEvent::RegisteredUsers(users)).await;
            }
            Message::UserStats(answer) => {
                if let Some(session) = answer.session {
                    let stats = Box::new(UserStats::from(&answer));
                    let _ = self.events.send(NetEvent::UserStats { session, stats }).await;
                }
            }
            Message::PermissionDenied(permission_denied) => {
                if permission_denied.permission == Some(Permissions::BAN.bits()) {
                    self.ban_questions.refused();
                }
                if permission_denied.permission == Some(Permissions::WRITE.bits()) {
                    self.rules_questions.refused(permission_denied.channel_id);
                }
                let _ = self.events.send(NetEvent::PermissionDenied(permission_denied)).await;
            }
            Message::TextMessage(text_message) => {
                let _ = self.events.send(NetEvent::TextMessage(text_message)).await;
            }
            Message::ServerConfig(server_config) => self.configured(server_config).await,
            // The key exchange at the start belongs to the handshake; these are the later ones. This copy of the key
            // material is wiped when the arm ends.
            Message::CryptSetup(crypt_setup) => {
                if let Some(voice) = self.voice.as_mut() {
                    voice.crypt_setup(&mut self.connection, &crypt_setup).await?;
                }
            }
            // A plaintext voice packet: no decryption, so it never asks for a new nonce.
            Message::UdpTunnel(payload) => self.voice_packet(&payload, Transport::Tunnel).await?,
            Message::Ping(ping) => self.pong(ping).await?,
            // The first four only matter during the handshake. rumble has no use for the others yet; `Other` is any wire
            // type outside the known catalog.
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
        }
        Ok(())
    }

    /// A user is new or changed.
    async fn user_announced(&mut self, user_state: UserState) {
        if user_state.session == Some(self.my_session) {
            self.own_channels.user_state(&user_state);
        }
        if let Some(voice) = self.voice.as_mut() {
            voice.user_announced(&user_state);
        }
        let _ = self.events.send(NetEvent::UserState(user_state)).await;
    }

    async fn user_removed(&mut self, user_remove: UserRemove) {
        if user_remove.session == self.my_session {
            self.removed = Some(DisconnectCause::Removed { ban: user_remove.ban() });
        }
        if let Some(voice) = self.voice.as_mut() {
            voice.user_removed(user_remove.session);
        }
        let _ = self.events.send(NetEvent::UserRemove(user_remove)).await;
    }

    /// The ban list, asked for to be shown or to be changed.
    async fn bans_answered(&mut self, present: BanList) -> Result<(), SendError> {
        match self.ban_questions.answered(present) {
            BanAnswer::Outdated => {}
            BanAnswer::List(bans) => {
                let _ = self.events.send(NetEvent::BanList(bans)).await;
            }
            BanAnswer::Update { list, kicks } => {
                self.connection.send_raw(MessageType::BanList, &list).await?;
                for (session, reason) in kicks {
                    let user_remove = UserRemove { session, reason: Some(reason), ban: Some(false), ..Default::default() };
                    self.connection.send_raw(MessageType::UserRemove, &user_remove).await?;
                }
                // The server does not say what it made of the list.
                self.connection.send_raw(MessageType::BanList, &self.ban_questions.ask()).await?;
            }
        }
        Ok(())
    }

    /// The access rules of a channel, asked for to be shown or to be changed.
    async fn rules_answered(&mut self, present: Acl) -> Result<(), SendError> {
        match self.rules_questions.answered(present) {
            Ok(answer) => {
                let _ = self.events.send(NetEvent::AccessRules(answer)).await;
            }
            Err([change, question]) => {
                self.connection.send_raw(MessageType::Acl, &change).await?;
                self.connection.send_raw(MessageType::Acl, &question).await?;
            }
        }
        Ok(())
    }

    /// The server's settings and limits, which the voice has to respect.
    async fn configured(&mut self, server_config: ServerConfig) {
        tracing::debug!(allow_html = ?server_config.allow_html, "server config received");
        let before = self.server_facts.max_bandwidth();
        self.server_facts.apply(&server_config);
        let limit = self.server_facts.max_bandwidth();
        if let Some(voice) = self.voice.as_mut().filter(|_| limit != before) {
            voice.limit_changed(&self.carried.options, before, limit).await;
        }
        if let Some(welcome_text) = server_config.welcome_text.as_deref().filter(|text| !text.is_empty()) {
            let _ = self.events.send(NetEvent::WelcomeText(welcome_text.to_string())).await;
        }
        let _ = self.events.send(NetEvent::ServerConfig(server_config)).await;
    }

    /// The answer to a TCP ping proves that the server is still there, and says how many voice packets reached it.
    async fn pong(&mut self, ping: Ping) -> Result<(), SendError> {
        self.pings.keepalive.on_pong();
        self.pings.tcp.answered(ping.timestamp(), ClockInstant::now());
        self.pings.received_by_server = PacketCount { good: ping.good(), late: ping.late(), lost: ping.lost() };
        if let Some(voice) = self.voice.as_mut() {
            voice.tcp_pong(&mut self.connection, &ping, self.pings.timestamp, &mut self.carried.transport.udp_known_broken).await?;
        }
        Ok(())
    }
}
