//! `rodio`-based `SoundEngine` for notification sounds, on its own output stream separate from the
//! voice I/O path (STEP 6b) per PLAN.md's audio constraints.

use std::io::Cursor;

use rodio::mixer::Mixer;
use rodio::{DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink};

use crate::audio::levels::{valid_volume, OutputVolume};

/// Notification events that map to a shipped `.ogg` asset (`assets/sounds/`). STEP 2 wired up the first
/// two; STEP 4 adds the channel-tree/user-roster events PLAN.md lists for it (see `state::roster`'s
/// sound-triage logic for exactly when each of these fires); STEP 5 adds `TextMessage`/
/// `PrivateTextMessage` (see `state::chat`'s sound-triage logic). `Warning`/`Information`/`CriticalError`/
/// `DebugInfo` are deliberately missing: in the original client they're generic log severities used across
/// dozens of unrelated call sites (cert errors, config warnings, …), and `rumble` plays no sound for those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SoundEvent {
    ServerConnected,
    ServerDisconnected,
    ChannelJoin,
    ChannelJoinConnect,
    ChannelLeave,
    ChannelLeaveDisconnect,
    SelfChannelJoin,
    SelfChannelJoinOther,
    UserJoin,
    UserLeave,
    UserRenamed,
    SelfMute,
    SelfUnmute,
    SelfDeaf,
    SelfUndeaf,
    OtherMutedOther,
    OtherSelfMute,
    ChannelListeningAdd,
    ChannelListeningRemove,
    UserKicked,
    YouKicked,
    YouMuted,
    YouMutedOther,
    PermissionDenied,
    TextMessage,
    PrivateTextMessage,
    /// Somebody records, or stops.
    Recording,
    /// STEP 6b: push-to-talk transmission cue (mirrors upstream's `bTxAudioCue`/`qsTxAudioCueOn`) —
    /// played optimistically from the key edge itself in `RumbleWindow`, same precedent as
    /// `SelfMute`/`SelfDeaf` (no server echo exists for either).
    PttOn,
    PttOff,
    /// The local user speaks while muted.
    SpeakingWhileMuted,
}

impl SoundEvent {
    /// The event's asset bytes, embedded at compile time so playback never depends on the shipped
    /// binary's install layout.
    fn asset(self) -> &'static [u8] {
        match self {
            SoundEvent::ServerConnected => include_bytes!("../../assets/sounds/ServerConnected.ogg"),
            SoundEvent::ServerDisconnected => include_bytes!("../../assets/sounds/ServerDisconnected.ogg"),
            SoundEvent::ChannelJoin => include_bytes!("../../assets/sounds/ChannelJoin.ogg"),
            SoundEvent::ChannelJoinConnect => include_bytes!("../../assets/sounds/ChannelJoinConnect.ogg"),
            SoundEvent::ChannelLeave => include_bytes!("../../assets/sounds/ChannelLeave.ogg"),
            SoundEvent::ChannelLeaveDisconnect => include_bytes!("../../assets/sounds/ChannelLeaveDisconnect.ogg"),
            SoundEvent::SelfChannelJoin => include_bytes!("../../assets/sounds/SelfChannelJoin.ogg"),
            SoundEvent::SelfChannelJoinOther => include_bytes!("../../assets/sounds/SelfChannelJoinOther.ogg"),
            SoundEvent::UserJoin => include_bytes!("../../assets/sounds/UserJoin.ogg"),
            SoundEvent::UserLeave => include_bytes!("../../assets/sounds/UserLeave.ogg"),
            SoundEvent::UserRenamed => include_bytes!("../../assets/sounds/UserRenamed.ogg"),
            SoundEvent::SelfMute => include_bytes!("../../assets/sounds/SelfMute.ogg"),
            SoundEvent::SelfUnmute => include_bytes!("../../assets/sounds/SelfUnmute.ogg"),
            SoundEvent::SelfDeaf => include_bytes!("../../assets/sounds/SelfDeaf.ogg"),
            SoundEvent::SelfUndeaf => include_bytes!("../../assets/sounds/SelfUndeaf.ogg"),
            SoundEvent::OtherMutedOther => include_bytes!("../../assets/sounds/OtherMutedOther.ogg"),
            SoundEvent::OtherSelfMute => include_bytes!("../../assets/sounds/OtherSelfMute.ogg"),
            SoundEvent::ChannelListeningAdd => include_bytes!("../../assets/sounds/ChannelListeningAdd.ogg"),
            SoundEvent::ChannelListeningRemove => include_bytes!("../../assets/sounds/ChannelListeningRemove.ogg"),
            SoundEvent::UserKicked => include_bytes!("../../assets/sounds/UserKicked.ogg"),
            SoundEvent::YouKicked => include_bytes!("../../assets/sounds/YouKicked.ogg"),
            SoundEvent::YouMuted => include_bytes!("../../assets/sounds/YouMuted.ogg"),
            SoundEvent::YouMutedOther => include_bytes!("../../assets/sounds/YouMutedOther.ogg"),
            SoundEvent::PermissionDenied => include_bytes!("../../assets/sounds/PermissionDenied.ogg"),
            SoundEvent::TextMessage => include_bytes!("../../assets/sounds/TextMessage.ogg"),
            SoundEvent::PrivateTextMessage => include_bytes!("../../assets/sounds/PrivateTextMessage.ogg"),
            SoundEvent::Recording => include_bytes!("../../assets/sounds/Recording.ogg"),
            SoundEvent::PttOn => include_bytes!("../../assets/sounds/PTT_On.ogg"),
            SoundEvent::PttOff => include_bytes!("../../assets/sounds/PTT_Off.ogg"),
            SoundEvent::SpeakingWhileMuted => include_bytes!("../../assets/sounds/SpeakingWhileMuted.ogg"),
        }
    }

    /// Every variant, so that a test can decode each of their files.
    #[cfg(test)]
    pub const ALL: &'static [SoundEvent] = &[
        SoundEvent::ServerConnected,
        SoundEvent::ServerDisconnected,
        SoundEvent::ChannelJoin,
        SoundEvent::ChannelJoinConnect,
        SoundEvent::ChannelLeave,
        SoundEvent::ChannelLeaveDisconnect,
        SoundEvent::SelfChannelJoin,
        SoundEvent::SelfChannelJoinOther,
        SoundEvent::UserJoin,
        SoundEvent::UserLeave,
        SoundEvent::UserRenamed,
        SoundEvent::SelfMute,
        SoundEvent::SelfUnmute,
        SoundEvent::SelfDeaf,
        SoundEvent::SelfUndeaf,
        SoundEvent::OtherMutedOther,
        SoundEvent::OtherSelfMute,
        SoundEvent::ChannelListeningAdd,
        SoundEvent::ChannelListeningRemove,
        SoundEvent::UserKicked,
        SoundEvent::YouKicked,
        SoundEvent::YouMuted,
        SoundEvent::YouMutedOther,
        SoundEvent::PermissionDenied,
        SoundEvent::TextMessage,
        SoundEvent::PrivateTextMessage,
        SoundEvent::Recording,
        SoundEvent::PttOn,
        SoundEvent::PttOff,
        SoundEvent::SpeakingWhileMuted,
    ];
}

/// Plays notification sounds on the default audio output device.
pub struct SoundEngine {
    // Keeping the sink alive keeps the output stream open; dropping it stops playback.
    _sink: MixerDeviceSink,
    mixer: Mixer,
    volume: OutputVolume,
}

impl SoundEngine {
    /// Opens the default audio output device. Fails if there is none — a caller should treat that as
    /// non-fatal (notification sounds are best-effort, never required to use the app).
    /// Each sound plays at what `volume` is when it starts.
    pub fn new(volume: OutputVolume) -> Result<Self, DeviceSinkError> {
        let sink = DeviceSinkBuilder::open_default_sink()?;
        let mixer = sink.mixer().clone();
        Ok(Self { _sink: sink, mixer, volume })
    }

    /// Plays `event`'s sound once at `volume`, a share of the output volume, detached (it keeps playing after this call
    /// returns).
    pub fn play(&self, event: SoundEvent, volume: f32) {
        let Ok(sound) = rodio::Decoder::new(Cursor::new(event.asset())) else { return };
        let player = rodio::Player::connect_new(&self.mixer);
        player.set_volume(self.volume.value() * valid_volume(volume));
        player.append(sound);
        player.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_event_asset_decodes() {
        for &event in SoundEvent::ALL {
            rodio::Decoder::new(Cursor::new(event.asset()))
                .unwrap_or_else(|e| panic!("{event:?} asset failed to decode: {e}"));
        }
    }
}
