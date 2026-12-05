//! Tokio-hosted network bridge to `mumble-client` (STEP 2).
//!
//! `mumble_client::connection::Connection` is generic over `tokio::io::{AsyncRead, AsyncWrite}` and
//! must be driven from inside a Tokio runtime, but `gpui` has its own executor that doesn't provide
//! one. Per PLAN.md's "Async runtime" constraint, this module owns a dedicated Tokio runtime on its
//! own OS thread and exposes the connection lifecycle to the UI side as a plain async channel of
//! [`NetEvent`]s, meant to be read from a `cx.spawn` task on the gpui executor.
//!
//! STEP 3 adds `client_cert_tls`: an alternate TLS connect path used when `ConnectParams::identity`
//! is set, presenting a `crate::identity::Identity` as a TLS client-authentication certificate (see
//! that module's doc for why this can't just be `mumble_client::tls::connect`).

mod bridge;
mod client_cert_tls;
pub mod trust_store;
mod voice;

pub use bridge::{ConnectParams, NetEvent, NetworkBridge, QualityPreset, SelfAudioState, TransmitMode, VoiceOptions};
