//! Tokio-hosted network bridge to `mumble-client` (STEP 2).
//!
//! `mumble_client::connection::Connection` is generic over `tokio::io::{AsyncRead, AsyncWrite}` and
//! must be driven from inside a Tokio runtime, but `gpui` has its own executor that doesn't provide
//! one. Per PLAN.md's "Async runtime" constraint, this module owns a dedicated Tokio runtime on its
//! own OS thread and exposes the connection lifecycle to the UI side as a plain async channel of
//! [`NetEvent`]s, meant to be read from a `cx.spawn` task on the gpui executor.
//!
//! The way of a connection: `bridge` is the handle the interface holds and `command` what it can ask, `command_loop`
//! runs on the network thread, `connect` makes a connection (`server_trust`: is the certificate trusted), `reconnect`
//! makes it again, `connection` runs it once it is up, and `event` is what the interface hears.
//!
//! STEP 3 adds `client_cert_tls`: the TLS client config used when `ConnectParams::identity` is set,
//! presenting a `crate::identity::Identity` as a TLS client-authentication certificate (since STEP 9.6
//! a thin adapter to `mumble_client::tls::client_config_with_client_auth`).

mod access_rules;
mod bans;
mod bridge;
mod client_cert_tls;
mod channel_edit;
mod command;
mod command_loop;
mod connect;
mod connection;
mod connection_report;
pub mod listening;
mod event;
mod reconnect;
mod recorder;
mod registered_users;
mod root_store;
mod server_trust;
mod server_watch;
mod start;
pub mod trust_store;
mod user_stats;
mod voice;
mod voice_targets;

#[cfg(test)]
pub use user_stats::ClientDetails;
pub use access_rules::{Access, AccessRules, Group, Rule, RulesAnswer, RulesChange, Subject, Token};
pub use bans::{Ban, BanChange, NewBan, LONGEST_BAN};
pub use channel_edit::{ChannelEdit, NewChannel};
pub use connection_report::ConnectionReport;
pub use reconnect::DisconnectCause;
pub use registered_users::{RegisteredUser, RegistrationChange};
pub use server_watch::{ServerAddress, ServerStatus};
pub use voice_targets::{Audience, AudienceChannel};
pub use user_stats::{PacketCount, Packets, Ping, UserStats};
pub use bridge::NetworkBridge;
pub use command::{ContentRequest, MuteChange, StatsScope, UserContent};
pub use event::NetEvent;
pub use server_trust::{TrustDecision, UntrustedReason};
pub use start::{server_key, ConnectParams, SelfAudioState};
pub use voice::{FallbackReason, QualityPreset, TransmitMode, TransportTransition, VoiceOptions, VoiceTransportState};
