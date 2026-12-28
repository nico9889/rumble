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
            Message::UserState(user_state) => self.user_announced(user_state).await?,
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
            Message::ServerConfig(server_config) => self.configured(server_config).await?,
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
    async fn user_announced(&mut self, user_state: UserState) -> Result<(), SendError> {
        if user_state.session == Some(self.my_session) {
            self.own_channels.user_state(&user_state);
        }
        if let Some(voice) = self.voice.as_mut() {
            voice.user_announced(&user_state);
        }
        let announcement = self.carried.recorder.user_state(&user_state, self.my_session, self.events);
        let _ = self.events.send(NetEvent::UserState(user_state)).await;
        self.announce_recording(announcement).await
    }

    async fn user_removed(&mut self, user_remove: UserRemove) {
        if user_remove.session == self.my_session {
            self.removed = Some(DisconnectCause::Removed { ban: user_remove.ban() });
        }
        if let Some(voice) = self.voice.as_mut() {
            voice.user_removed(user_remove.session);
        }
        self.carried.recorder.user_removed(user_remove.session);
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
    async fn configured(&mut self, server_config: ServerConfig) -> Result<(), SendError> {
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
        let announcement = self.carried.recorder.configured(server_config.recording_allowed, self.events);
        let _ = self.events.send(NetEvent::ServerConfig(server_config)).await;
        self.announce_recording(announcement).await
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

#[cfg(test)]
mod tests {
    use mumble_client::connection::Connection;
    use mumble_client::mumble_proto::tcp::{self, PermissionDenied, PermissionQuery, RequestBlob, UserList};

    use super::*;
    use crate::audio::levels::OutputVolume;
    use crate::net::access_rules::{RulesAnswer, RulesChange};
    use crate::net::bans::BanChange;
    use crate::net::command::{ConnectionCommand, ContentRequest, StatsScope};
    use crate::net::connection::tests::{disconnected, drive_connection, exchange, exchange_and_follow_up, test_client_info, test_connection_commands, test_credentials, ServerAnswer};
    use crate::net::registered_users::RegistrationChange;
    use crate::net::start::{AudioHandles, Carried};
    use crate::net::voice::{VoiceSetup, VoiceTransportState};
    use crate::net::{NewBan, Token};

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
}
