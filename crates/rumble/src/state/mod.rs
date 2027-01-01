//! Application state shared between the network bridge and the UI. STEP 2 introduces the first
//! slice: connection lifecycle. STEP 4 adds the channel/user roster (`roster` submodule). STEP 5 adds
//! chat scrollback (`chat` submodule).

mod avatar;
mod blob;
mod channel_order;
mod chat;
mod find;
mod global_shortcuts;
mod key_combo;
mod notices;
mod permissions;
mod preferences;
mod roster;
mod server_limits;
mod settings;
mod shortcuts;
mod target_keys;
mod window_geometry;

#[cfg(test)]
pub(crate) use avatar::test_support as avatar_test_support;
pub use avatar::Avatar;
pub use blob::Blob;
pub use channel_order::Place;
#[cfg(test)]
pub(crate) use chat::MAX_MESSAGES;
pub use chat::{format_date_and_time, format_permission_denied, format_timestamp, ChatLog, ChatMessage, MessageScope};
pub use find::{find, Matches};
pub use global_shortcuts::{offers, readable_key, GlobalAction, Offer, Presses};
pub use key_combo::KeyCombo;
pub use notices::{roster_notice, DesktopText, Notice, NoticeKind, NoticeSettings, Parties, Ways, Whispers};
pub use permissions::KnownPermissions;
pub use preferences::LinkWarningPreference;
pub use roster::{forget_channels, forget_session, Roster, Channel, EmptyChannels, Row, RowFilters, RowKind, User};
pub use server_limits::{ServerLimits, TooLong};
pub use settings::{ChatLayout, ClosingWhileConnected, KeyOwner, LocalUserPrefs, NotSaved, OtherName, Settings, SettingsStore, ThemeModeChoice};
pub use shortcuts::{ShortcutAction, TriggerKind};
pub use target_keys::{in_words, ChannelChoice, Reach, SavedUser, ShoutTarget, SpeechTarget, TargetAction, TargetKey};
pub use window_geometry::WindowGeometry;

use crate::net::NetEvent;

/// Basic connected/disconnected/error state (PLAN.md STEP 2), folded from the network bridge's
/// [`NetEvent`] stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ConnectionState {
    #[default]
    Disconnected,
    Connected,
    Error(String),
}

impl ConnectionState {
    /// Folds one [`NetEvent`] into the next connection state. Roster-shaped events (`ChannelState` and
    /// friends) don't affect connection state — that's `Roster::apply_*`'s job, driven separately from
    /// the same event stream (see `event_loop.rs`).
    pub fn apply(&mut self, event: &NetEvent) {
        match event {
            NetEvent::ServerConnected { .. } => *self = ConnectionState::Connected,
            NetEvent::ServerDisconnected { cause, .. } => {
                *self = cause.text().map_or(ConnectionState::Disconnected, ConnectionState::Error);
            }
            NetEvent::ChannelState(_)
            | NetEvent::ChannelRemove(_)
            | NetEvent::UserState(_)
            | NetEvent::UserRemove(_)
            | NetEvent::InitialSyncComplete
            | NetEvent::PermissionDenied(_)
            | NetEvent::PermissionsGranted { .. }
            | NetEvent::PermissionsDropped
            | NetEvent::UserStats { .. }
            | NetEvent::BanList(_)
            | NetEvent::AccessRules(_)
            | NetEvent::RegisteredNames(_)
            | NetEvent::RegisteredUsers(_)
            | NetEvent::TextMessage(_)
            | NetEvent::ServerConfig(_)
            | NetEvent::VoiceUnavailable { .. }
            | NetEvent::VoiceTransportChanged { .. }
            | NetEvent::TalkingChanged { .. }
            | NetEvent::SpeakingWhileMuted
            | NetEvent::WelcomeText(_)
            | NetEvent::VoiceLimited { .. }
            | NetEvent::Reconnecting
            | NetEvent::Recording(_)
            | NetEvent::RecordingRefused(_)
            | NetEvent::CertificateUntrusted { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::DisconnectCause;

    #[test]
    fn starts_disconnected() {
        assert_eq!(ConnectionState::default(), ConnectionState::Disconnected);
    }

    #[test]
    fn server_connected_transitions_to_connected() {
        let mut state = ConnectionState::Disconnected;
        state.apply(&NetEvent::ServerConnected { session: 7 });
        assert_eq!(state, ConnectionState::Connected);
    }

    #[test]
    fn clean_disconnect_transitions_to_disconnected() {
        let mut state = ConnectionState::Connected;
        state.apply(&NetEvent::ServerDisconnected { cause: DisconnectCause::ByUser, retry_in: None });
        assert_eq!(state, ConnectionState::Disconnected);
    }

    #[test]
    fn disconnect_with_a_reason_transitions_to_error() {
        let mut state = ConnectionState::Connected;
        state.apply(&NetEvent::ServerDisconnected { cause: DisconnectCause::Lost(Some("connection reset".into())), retry_in: None });
        assert_eq!(state, ConnectionState::Error("connection reset".into()));
    }

    #[test]
    fn talking_changed_does_not_affect_connection_state() {
        let mut state = ConnectionState::Connected;
        state.apply(&NetEvent::TalkingChanged { session: 1, talking: Some(crate::audio::levels::HeardAs::Speech) });
        assert_eq!(state, ConnectionState::Connected);
    }
}
