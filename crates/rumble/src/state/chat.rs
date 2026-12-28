//! Chat scrollback (PLAN.md STEP 5): folds `NetEvent::TextMessage` into a list of sanitized, renderable
//! messages, deciding which notification sound (if any) each one plays.
//!
//! Scope precedence (`tree_id` > `channel_id` > `session`) and the sound choice (`PrivateTextMessage`
//! only when the message has no `tree_id`/`channel_id` and does have a `session`) are a direct port of
//! the original client's `MainWindow::msgTextMessage` (`mumble/src/mumble/Messages.cpp`). Not ported:
//! `pSrc->bLocalIgnore` (a per-user ignore list rumble doesn't have yet) and everything TTS-related
//! (`overrideTTS`/`bTTSNoScope`/`bTTSNoAuthor` — PLAN.md's post-v1 STEP 14).

use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use mumble_client::mumble_proto::tcp::{permission_denied::DenyType, PermissionDenied, TextMessage};
use mumble_client::permissions::Permissions;

use crate::chat::{sanitize, Block, Document, Inline, TextRun};
use crate::sound::SoundEvent;
use crate::state::Roster;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageScope {
    Tree,
    Channel,
    Private,
    /// No `tree_id`/`channel_id`/`session` on the wire message — a message from the server itself.
    Unscoped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub scope: MessageScope,
    /// `true` only for [`push_system_message`](ChatLog::push_system_message) notices — the explicit
    /// signal `ui::chat::render_message` branches on to render the subtle "HH:MM Server: text" line
    /// instead of a bubble. Deliberately a separate field from `sender_name.is_none()`: a real incoming
    /// message can also have `sender_name: None` (the actor isn't yet known to the roster, e.g. before
    /// initial sync completes), and that must still render as a normal message, not an anonymized
    /// system notice.
    pub is_system: bool,
    /// Sender display name. `None` for server-originated messages (`actor` unset on the wire) — `ui::chat`
    /// falls back to a "Server" label for those, matching the original's `tr("Server", "message from")`.
    /// `ChatLog` has no roster access itself, so resolving a session to a name is the caller's job (see
    /// the event loop (`event_loop.rs`), which looks it up in `Roster` before calling [`ChatLog::push_incoming`]).
    pub sender_name: Option<String>,
    /// STEP 5.5: session id of the sender, when known — lets `ui::chat` make the sender's name in the
    /// message header clickable (selects them in the roster tree), mirroring the original's `clientid:`
    /// log links (`Log::formatClientUser`, `mumble/src/mumble/Log.cpp`). `None` alongside `sender_name`
    /// for system/server messages, and for an outgoing message sent before the local session id is
    /// known (shouldn't happen in practice — sending requires a channel, which requires being synced).
    pub sender_session: Option<u32>,
    /// STEP 5.5: channel id the message was sent to, when the wire message (or, for an outgoing
    /// message, the compose target) actually names one — lets `ui::chat` show a small clickable channel
    /// badge in the header, mirroring the original's `channelid:` log links. `None` for
    /// private/unscoped messages, which have no single channel to point at.
    pub channel_id: Option<u32>,
    /// STEP 8.1: recipient session for the local user's own outgoing private message (`ui::
    /// roster_actions`'s "Send Message..." dialog) — `None` for everything else, *including* an
    /// incoming private message (its `sender_session` already identifies who it's from; this field only
    /// exists because an outgoing message's `sender_session` is the local user's own session, which
    /// can't also carry "who I sent it to"). Lets `ui::chat` render "To \<name\>" for an own private
    /// message the same clickable way `sender_session`/`channel_id` already do for "From"/channel.
    pub target_session: Option<u32>,
    pub document: Document,
    /// A file or a folder that a notice is about, to be opened from it.
    pub place: Option<PathBuf>,
    /// Wall-clock time the message was folded into the log (STEP 5.1) — rendered next to the sender name
    /// in `ui::chat` via [`format_timestamp`]. Captured locally at fold time, not read off the wire: the
    /// protocol's `TextMessage` carries no timestamp of its own.
    pub timestamp: SystemTime,
    /// `true` for the local user's own outgoing messages (STEP 5.1) — `ui::chat` gives these a distinct
    /// bubble color. Set explicitly at push time rather than compared against the local display name, to
    /// avoid a false positive if another user happens to share that name.
    pub own: bool,
}

/// After this long somebody's next message says again who writes.
const SAME_GROUP: Duration = Duration::from_secs(5 * 60);

impl ChatMessage {
    /// Whether this message, right after `previous`, is from the same person to the same place, so that both need to say so
    /// only once.
    pub fn continues(&self, previous: &Self) -> bool {
        let ends = |message: &Self| (message.scope, message.own, message.sender_session, message.channel_id, message.target_session);
        !self.is_system
            && !previous.is_system
            && ends(self) == ends(previous)
            && self.sender_name == previous.sender_name
            // An error means that the clock was set back.
            && self.timestamp.duration_since(previous.timestamp).is_ok_and(|pause| pause < SAME_GROUP)
    }
}

/// How many messages the log keeps: far more than anyone scrolls back through in a session, while a busy or hostile server
/// cannot make it grow without end.
pub const MAX_MESSAGES: usize = 1000;

/// How much the image files of all kept messages may take together: eight of the largest images rumble accepts (8 MiB
/// each), or about 700 that just fit the 128 KiB a server allows for an image unless its operator changes it.
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// The latest messages. A message is known by its id: ids go up by one and are never used twice, so an id still names the
/// same message, or none, after older messages were dropped.
#[derive(Debug, Default)]
pub struct ChatLog {
    pub messages: VecDeque<ChatMessage>,
    /// The id of the oldest message, or of the next one if there is none.
    first_id: u32,
    /// The size of all image files in `messages`.
    image_bytes: usize,
}

impl ChatLog {
    /// The ids of the kept messages.
    pub fn ids(&self) -> Range<u32> {
        self.first_id..self.first_id + self.messages.len() as u32
    }

    pub fn get(&self, id: u32) -> Option<&ChatMessage> {
        self.messages.get(id.checked_sub(self.first_id)? as usize)
    }

    pub(crate) fn push(&mut self, message: ChatMessage) {
        self.push_within(message, MAX_MESSAGES, MAX_IMAGE_BYTES);
    }

    /// Adds a message at the end. Of more than `max_messages` the oldest is dropped; while the images take more than
    /// `max_image_bytes`, the oldest messages lose their images but keep their text. The new message always stays whole.
    fn push_within(&mut self, message: ChatMessage, max_messages: usize, max_image_bytes: usize) {
        while self.messages.len() >= max_messages {
            let Some(dropped) = self.messages.pop_front() else { break };
            self.first_id += 1;
            self.image_bytes -= image_bytes(&dropped.document);
        }
        self.image_bytes += image_bytes(&message.document);
        for older in &mut self.messages {
            if self.image_bytes <= max_image_bytes {
                break;
            }
            self.image_bytes -= image_bytes(&older.document);
            older.document.forget_images();
        }
        self.messages.push_back(message);
    }

    /// STEP 8.1: the log context menu's "Clear" — wipes the scrollback immediately, no confirmation
    /// dialog (mirrors the original client's own `MainWindow::on_qaLogClear_triggered`, `mumble/src/
    /// mumble/MainWindow.cpp`, which likewise doesn't ask). Client-side only: nothing is sent to the
    /// server, and other clients' scrollback is unaffected.
    pub fn clear(&mut self) {
        self.first_id = self.ids().end;
        self.messages.clear();
        self.image_bytes = 0;
    }

    /// Folds one incoming `TextMessage` into the log, returning the sound it should play.
    pub fn push_incoming(&mut self, message: &TextMessage, sender_name: Option<String>) -> SoundEvent {
        let scope = if !message.tree_id.is_empty() {
            MessageScope::Tree
        } else if !message.channel_id.is_empty() {
            MessageScope::Channel
        } else if !message.session.is_empty() {
            MessageScope::Private
        } else {
            MessageScope::Unscoped
        };
        let document = sanitize::sanitize(&message.message);
        let channel_id = message.channel_id.first().copied();
        self.push(ChatMessage {
            scope,
            is_system: false,
            sender_name,
            sender_session: message.actor,
            channel_id,
            target_session: None,
            document,
            place: None,
            timestamp: SystemTime::now(),
            own: false,
        });
        if scope == MessageScope::Private { SoundEvent::PrivateTextMessage } else { SoundEvent::TextMessage }
    }

    /// Records a message the local user just composed and sent, for local echo — the server never
    /// echoes a `TextMessage` back to its own sender, so without this the sender's own scrollback would
    /// silently miss everything they typed. No sound: sending never plays a notification, in the
    /// original either. `target_session` is `Some` only for an outgoing private message (STEP 8.1's
    /// "Send Message..." dialog, see `ChatMessage::target_session`'s doc) — the compose box's own
    /// channel-targeted sends always pass `None`.
    pub fn push_outgoing(
        &mut self,
        scope: MessageScope,
        sender_name: String,
        sender_session: Option<u32>,
        channel_id: Option<u32>,
        target_session: Option<u32>,
        html: &str,
    ) {
        self.push(ChatMessage {
            scope,
            is_system: false,
            sender_name: Some(sender_name),
            sender_session,
            channel_id,
            target_session,
            document: sanitize::sanitize(html),
            place: None,
            timestamp: SystemTime::now(),
            own: true,
        });
    }

    /// Records a server-originated notice (currently just `PermissionDenied` — see
    /// [`format_permission_denied`]) with no sender, styled distinctly (italic) from a real chat
    /// message. **Without this, a denied `TextMessage` send is invisible**: `push_outgoing`'s local
    /// echo happens unconditionally when the compose box sends, regardless of whether the server later
    /// accepts it — mirrors a real bug this port had (STEP 5's own send path optimistically echoes
    /// before any server confirmation, exactly like the original client does, but unlike the original,
    /// rumble had nothing surfacing the denial when the server rejects it, so a permission-denied send
    /// looked identical to a successful one). The original routes `PermissionDenied` through the same
    /// `Log` widget as regular messages (`MainWindow::msgPermissionDenied`,
    /// `mumble/src/mumble/Messages.cpp`); this does the same via `ChatLog` instead of a separate
    /// notification-only path.
    pub fn push_system_message(&mut self, text: impl Into<String>) {
        self.push_system(plain(text));
    }

    /// [`Self::push_system_message`] about a file or a folder.
    pub fn push_notice_about(&mut self, text: impl Into<String>, place: Option<PathBuf>) {
        self.push(ChatMessage { place, ..notice(plain(text)) });
    }

    /// Bugfix (user-reported: connecting to a server never showed its welcome message): like
    /// [`Self::push_system_message`], but sanitizes `html` (`chat::sanitize`, the same pipeline an
    /// incoming chat message goes through) instead of showing it as a single italic plain-text run —
    /// server admins often put real HTML formatting (bold, links) in a welcome message, and the
    /// original client renders it as rich text too (`Log::log`, not `Log::logHtml`... — same widget
    /// either way). See `net::NetEvent::WelcomeText`'s doc for where this text comes from.
    pub fn push_sanitized_system_message(&mut self, html: &str) {
        self.push_system(sanitize::sanitize(html));
    }

    /// Shared by [`Self::push_system_message`]/[`Self::push_sanitized_system_message`], which differ
    /// only in how `document` gets built — every other field of a system notice (unscoped, no
    /// sender, timestamped now) is identical between the two.
    fn push_system(&mut self, document: Document) {
        self.push(notice(document));
    }
}

fn plain(text: impl Into<String>) -> Document {
    let run = TextRun { text: text.into(), italic: true, ..TextRun::default() };
    Document(vec![Block::Paragraph(vec![Inline::Text(run)])])
}

fn notice(document: Document) -> ChatMessage {
    ChatMessage {
        scope: MessageScope::Unscoped,
        is_system: true,
        sender_name: None,
        sender_session: None,
        channel_id: None,
        target_session: None,
        document,
        place: None,
        timestamp: SystemTime::now(),
        own: false,
    }
}

/// The size of the image files in `document`.
fn image_bytes(document: &Document) -> usize {
    document.images().iter().map(|image| image.bytes().len()).sum()
}

/// Formats a message timestamp as local `HH:MM` (STEP 5.1), matching the original client's log
/// (`[HH:MM:SS]` prefix in `MainWindow`'s log widget, trimmed to minutes here — seconds add noise
/// without much value for a chat log). Takes the instant explicitly rather than reading the clock itself,
/// so it stays a pure, deterministically testable function.
pub fn format_timestamp(instant: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Local> = instant.into();
    datetime.format("%H:%M").to_string()
}

/// The date and the time of day, for texts that are read on another day.
pub fn format_date_and_time(instant: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Local> = instant.into();
    datetime.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// What a missing permission would have allowed, to continue "You may not".
fn permission_action(permission: u32) -> Option<&'static str> {
    const ACTIONS: [(Permissions, &str); 17] = [
        (Permissions::WRITE, "change"),
        (Permissions::TRAVERSE, "look into"),
        (Permissions::ENTER, "enter"),
        (Permissions::SPEAK, "speak in"),
        (Permissions::MUTE_DEAFEN, "mute or deafen others in"),
        (Permissions::MOVE, "move users in"),
        (Permissions::MAKE_CHANNEL, "add channels in"),
        (Permissions::LINK_CHANNEL, "link channels with"),
        (Permissions::WHISPER, "whisper to"),
        (Permissions::TEXT_MESSAGE, "send messages to"),
        (Permissions::MAKE_TEMP_CHANNEL, "add temporary channels in"),
        (Permissions::LISTEN, "listen to"),
        (Permissions::KICK, "kick users from"),
        (Permissions::BAN, "ban users from"),
        (Permissions::REGISTER, "register users on"),
        (Permissions::SELF_REGISTER, "register yourself on"),
        (Permissions::RESET_USER_CONTENT, "reset comments and avatars in"),
    ];
    ACTIONS.into_iter().find(|(known, _)| known.bits() == permission).map(|(_, action)| action)
}

/// A missing permission in words: which one, where, and whose if not the local user's.
fn missing_permission(pd: &PermissionDenied, roster: &Roster) -> Option<String> {
    let action = permission_action(pd.permission?)?;
    let channel = roster.channel_display_name(pd.channel_id?)?;
    Some(match pd.session.filter(|session| roster.my_session != Some(*session)) {
        Some(session) => format!("Denied: {} may not {action} {channel}.", roster.user_display_name(session)?),
        None => format!("Denied: you may not {action} {channel}."),
    })
}

/// Says a refusal of the server in words, for [`ChatLog::push_system_message`] and for whoever waits for the answer. Same
/// cases as `MainWindow::msgPermissionDenied` (`mumble/src/mumble/Messages.cpp`), without its Easter egg (`H9K`).
pub fn format_permission_denied(pd: &PermissionDenied, roster: &Roster) -> String {
    let deny_type = pd.r#type.and_then(|t| DenyType::try_from(t).ok());
    let missing = if deny_type == Some(DenyType::Permission) { missing_permission(pd, roster) } else { None };
    if let Some(text) = missing {
        return text;
    }
    match deny_type {
        Some(DenyType::SuperUser) => "Denied: Cannot modify SuperUser.".to_string(),
        Some(DenyType::ChannelName) => {
            "Denied: the server doesn't accept this channel name, or there is already a channel with it in the same place.".to_string()
        }
        Some(DenyType::TextTooLong) => "Denied: Text message too long.".to_string(),
        Some(DenyType::TemporaryChannel) => "Denied: Operation not permitted in temporary channel.".to_string(),
        Some(DenyType::UserName) => match &pd.name {
            Some(name) => format!("According to the server's configuration, the username {name} is considered invalid."),
            None => "According to the server's configuration, the username is considered invalid.".to_string(),
        },
        Some(DenyType::ChannelFull) => "Channel is full.".to_string(),
        Some(DenyType::NestingLimit) => "Channel nesting limit reached.".to_string(),
        Some(DenyType::ChannelCountLimit) => {
            "Channel count limit reached. Need to delete channels before creating new ones.".to_string()
        }
        Some(DenyType::ChannelListenerLimit) => "No more listeners allowed in this channel.".to_string(),
        Some(DenyType::UserListenerLimit) => {
            "You are not allowed to listen to more channels than you currently are.".to_string()
        }
        Some(DenyType::MissingCertificate) => {
            match pd.session.filter(|session| roster.my_session != Some(*session)).and_then(|session| roster.user_display_name(session)) {
                Some(name) => format!("Denied: {name} has no certificate."),
                None => "Denied: you need a certificate for this.".to_string(),
            }
        }
        _ => match &pd.reason {
            Some(reason) => format!("Denied: {reason}."),
            None => "Permission denied.".to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;
    use crate::chat::{Block, Inline, TextRun};

    fn message(tree_id: Vec<u32>, channel_id: Vec<u32>, session: Vec<u32>) -> TextMessage {
        TextMessage { tree_id, channel_id, session, message: "hi".into(), ..Default::default() }
    }

    #[test]
    fn a_missing_permission_is_said_in_words() {
        let mut roster = Roster { my_session: Some(1), ..Default::default() };
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let denied = |session, channel_id, permission: Permissions| {
            let reason = Some("server's words".to_string());
            let pd = PermissionDenied {
                r#type: Some(DenyType::Permission as i32),
                permission: Some(permission.bits()),
                channel_id: Some(channel_id),
                session: Some(session),
                reason,
                ..Default::default()
            };
            format_permission_denied(&pd, &roster)
        };
        assert_eq!(denied(1, 0, Permissions::MAKE_CHANNEL), "Denied: you may not add channels in Root.");
        assert_eq!(denied(2, 0, Permissions::ENTER), "Denied: bob may not enter Root.");
        assert_eq!(denied(1, 9, Permissions::ENTER), "Denied: server's words.", "an unknown channel");
        assert_eq!(denied(1, 0, Permissions::NONE), "Denied: server's words.", "an unknown permission");
    }

    #[test]
    fn messages_of_one_person_to_one_place_belong_together() {
        let mut log = ChatLog::default();
        log.push_outgoing(MessageScope::Channel, "me".into(), Some(1), Some(0), None, "text");
        let first = log.get(0).unwrap().clone();
        let later = |seconds| ChatMessage { timestamp: first.timestamp + Duration::from_secs(seconds), ..first.clone() };
        assert!(later(0).continues(&first) && later(299).continues(&first));
        assert!(!later(300).continues(&first), "after a while the name is there again");
        assert!(!first.continues(&later(1)), "the clock was set back");
        let others = [
            ChatMessage { sender_session: Some(2), ..later(1) },
            ChatMessage { sender_name: Some("renamed".into()), ..later(1) },
            ChatMessage { own: false, ..later(1) },
            ChatMessage { channel_id: Some(3), ..later(1) },
            ChatMessage { scope: MessageScope::Tree, ..later(1) },
            ChatMessage { scope: MessageScope::Private, channel_id: None, target_session: Some(2), ..later(1) },
            ChatMessage { is_system: true, ..later(1) },
        ];
        for other in others {
            assert!(!other.continues(&first) && !first.continues(&ChatMessage { timestamp: first.timestamp, ..other.clone() }), "{other:?}");
        }
    }

    #[test]
    fn channel_message_plays_text_message_sound() {
        let mut log = ChatLog::default();
        let sound = log.push_incoming(&message(vec![], vec![3], vec![]), Some("alice".into()));
        assert_eq!(sound, SoundEvent::TextMessage);
        assert_eq!(log.messages[0].scope, MessageScope::Channel);
    }

    /// Regression test for STEP 5.5: `sender_session`/`channel_id` must be captured from the wire
    /// message so `ui::chat` can make the header clickable — before this they weren't tracked at all.
    #[test]
    fn incoming_message_captures_sender_session_and_channel_id() {
        let mut log = ChatLog::default();
        let msg = TextMessage { actor: Some(9), ..message(vec![], vec![3], vec![]) };
        log.push_incoming(&msg, Some("alice".into()));
        assert_eq!(log.messages[0].sender_session, Some(9));
        assert_eq!(log.messages[0].channel_id, Some(3));
    }

    #[test]
    fn private_message_has_no_channel_id() {
        let mut log = ChatLog::default();
        log.push_incoming(&message(vec![], vec![], vec![7]), Some("alice".into()));
        assert_eq!(log.messages[0].channel_id, None);
    }

    /// STEP 8.1: the log context menu's "Clear".
    #[test]
    fn clear_empties_the_log() {
        let mut log = ChatLog::default();
        log.push_incoming(&message(vec![], vec![3], vec![]), Some("alice".into()));
        log.push_system_message("a notice");
        assert_eq!(log.messages.len(), 2);

        log.clear();
        assert!(log.messages.is_empty());
    }

    fn texts(log: &ChatLog) -> Vec<String> {
        log.messages.iter().map(|message| message.document.to_plain_text()).collect()
    }

    #[test]
    fn only_the_latest_messages_are_kept_and_their_ids_stay() {
        let mut log = ChatLog::default();
        for n in 0..MAX_MESSAGES + 3 {
            log.push_system_message(format!("{n}"));
        }
        assert_eq!(log.messages.len(), MAX_MESSAGES);
        assert_eq!(log.ids(), 3..MAX_MESSAGES as u32 + 3);
        assert_eq!(log.get(2), None, "dropped");
        assert_eq!(log.get(3).map(|message| message.document.to_plain_text()).as_deref(), Some("3"));
        assert_eq!(log.get(MAX_MESSAGES as u32 + 3), None, "not there yet");

        log.clear();
        log.push_system_message("after");
        assert_eq!(log.ids(), MAX_MESSAGES as u32 + 3..MAX_MESSAGES as u32 + 4, "an id is not used again after clearing");
    }

    #[test]
    fn the_oldest_images_go_first_when_they_take_too_much_and_the_text_stays() {
        let picture = |text: &str| {
            let html = format!("{text}{}", crate::chat::rich_text::image_html(&crate::chat::model::test_support::image(20, 20)));
            ChatMessage { document: sanitize::sanitize(&html), ..notice(Document::default()) }
        };
        let one = image_bytes(&picture("").document);
        assert!(one > 0);
        let forgotten = |log: &ChatLog| log.messages.iter().map(|message| message.document.images()[0].is_forgotten()).collect::<Vec<_>>();

        let mut log = ChatLog::default();
        for text in ["a", "b", "c"] {
            log.push_within(picture(text), 3, 2 * one);
        }
        assert_eq!(forgotten(&log), [true, false, false]);
        assert_eq!(texts(&log), ["a[image]", "b[image]", "c[image]"]);
        assert_eq!(log.image_bytes, 2 * one);

        log.push_within(picture("d"), 3, 2 * one);
        assert_eq!(texts(&log), ["b[image]", "c[image]", "d[image]"]);
        assert_eq!(forgotten(&log), [true, false, false]);
        assert_eq!(log.image_bytes, 2 * one, "a dropped message is no longer counted");

        log.push_within(picture("e"), 3, one - 1);
        assert_eq!(forgotten(&log), [true, true, false], "the new message stays whole");
        assert_eq!(log.image_bytes, one);
        log.clear();
        assert_eq!(log.image_bytes, 0);
    }

    #[test]
    fn private_message_plays_private_text_message_sound() {
        let mut log = ChatLog::default();
        let sound = log.push_incoming(&message(vec![], vec![], vec![7]), Some("alice".into()));
        assert_eq!(sound, SoundEvent::PrivateTextMessage);
        assert_eq!(log.messages[0].scope, MessageScope::Private);
    }

    #[test]
    fn tree_takes_precedence_over_channel_and_session() {
        let mut log = ChatLog::default();
        log.push_incoming(&message(vec![0], vec![3], vec![7]), None);
        assert_eq!(log.messages[0].scope, MessageScope::Tree);
    }

    #[test]
    fn channel_takes_precedence_over_session() {
        let mut log = ChatLog::default();
        log.push_incoming(&message(vec![], vec![3], vec![7]), None);
        assert_eq!(log.messages[0].scope, MessageScope::Channel);
    }

    #[test]
    fn unscoped_message_has_no_target_and_plays_the_non_private_sound() {
        let mut log = ChatLog::default();
        let sound = log.push_incoming(&message(vec![], vec![], vec![]), None);
        assert_eq!(sound, SoundEvent::TextMessage);
        assert_eq!(log.messages[0].scope, MessageScope::Unscoped);
    }

    #[test]
    fn message_body_is_sanitized() {
        let mut log = ChatLog::default();
        let mut msg = message(vec![], vec![3], vec![]);
        msg.message = "<b>bold</b>".into();
        log.push_incoming(&msg, None);
        assert_eq!(
            log.messages[0].document,
            Document(vec![Block::Paragraph(vec![Inline::Text(TextRun { bold: true, ..TextRun::plain("bold") })])])
        );
    }

    #[test]
    fn incoming_and_system_messages_are_not_own() {
        let mut log = ChatLog::default();
        log.push_incoming(&message(vec![], vec![3], vec![]), Some("alice".into()));
        log.push_system_message("Permission denied.");
        assert!(!log.messages[0].own);
        assert!(!log.messages[1].own);
    }

    #[test]
    fn format_timestamp_renders_local_hour_and_minute() {
        // A fixed instant rather than `SystemTime::now()`, so the assertion doesn't depend on the local
        // timezone of whatever machine/CI runs this test having a specific UTC offset baked in — instead
        // this recomputes the expected string from `chrono::Local` the same way `format_timestamp` does,
        // just via the public API instead of duplicating its internals.
        let instant = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let expected: chrono::DateTime<chrono::Local> = instant.into();
        assert_eq!(format_timestamp(instant), expected.format("%H:%M").to_string());
    }

    #[test]
    fn outgoing_message_is_recorded_with_no_sound() {
        let mut log = ChatLog::default();
        log.push_outgoing(MessageScope::Channel, "me".into(), Some(1), Some(3), None, "hello");
        assert_eq!(log.messages.len(), 1);
        assert_eq!(log.messages[0].sender_name.as_deref(), Some("me"));
        assert_eq!(log.messages[0].sender_session, Some(1));
        assert_eq!(log.messages[0].channel_id, Some(3));
        assert!(log.messages[0].own);
        assert_eq!(log.messages[0].target_session, None);
    }

    /// STEP 8.1: an outgoing private message records `target_session` (the recipient) — `sender_session`
    /// alone can't carry that, since it's always the local user's own session for an own message.
    #[test]
    fn outgoing_private_message_records_the_recipient_as_target_session() {
        let mut log = ChatLog::default();
        log.push_outgoing(MessageScope::Private, "me".into(), Some(1), None, Some(9), "hi there");
        assert_eq!(log.messages[0].target_session, Some(9));
        assert_eq!(log.messages[0].channel_id, None);
    }

    #[test]
    fn system_message_has_no_sender_and_is_italicized() {
        let mut log = ChatLog::default();
        log.push_system_message("Permission denied.");
        assert_eq!(log.messages.len(), 1);
        assert_eq!(log.messages[0].sender_name, None);
        assert_eq!(log.messages[0].scope, MessageScope::Unscoped);
        assert_eq!(
            log.messages[0].document,
            Document(vec![Block::Paragraph(vec![Inline::Text(TextRun {
                italic: true,
                ..TextRun::plain("Permission denied.")
            })])])
        );
    }

    /// Bugfix: unlike `push_system_message`, this sanitizes its input as HTML instead of showing it
    /// verbatim as italic plain text — a welcome message's `<b>`/`<a href>` formatting must survive.
    #[test]
    fn sanitized_system_message_renders_html_instead_of_showing_tags_verbatim() {
        let mut log = ChatLog::default();
        log.push_sanitized_system_message("Welcome to <b>our server</b>!");
        assert_eq!(log.messages.len(), 1);
        assert!(log.messages[0].is_system);
        assert_eq!(log.messages[0].sender_name, None);
        assert_eq!(
            log.messages[0].document,
            Document(vec![Block::Paragraph(vec![
                Inline::Text(TextRun::plain("Welcome to ")),
                Inline::Text(TextRun { bold: true, ..TextRun::plain("our server") }),
                Inline::Text(TextRun::plain("!")),
            ])])
        );
    }

    fn permission_denied(deny_type: Option<DenyType>, reason: Option<&str>, name: Option<&str>) -> PermissionDenied {
        PermissionDenied {
            r#type: deny_type.map(|t| t as i32),
            reason: reason.map(String::from),
            name: name.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn permission_denied_with_a_reason_shows_it() {
        let pd = permission_denied(Some(DenyType::Text), Some("no TextMessage permission"), None);
        assert_eq!(format_permission_denied(&pd, &Roster::default()), "Denied: no TextMessage permission.");
    }

    #[test]
    fn permission_denied_with_no_type_or_reason_is_generic() {
        let pd = permission_denied(None, None, None);
        assert_eq!(format_permission_denied(&pd, &Roster::default()), "Permission denied.");
    }

    #[test]
    fn permission_denied_username_uses_the_name_when_present() {
        let pd = permission_denied(Some(DenyType::UserName), None, Some("bad name"));
        assert_eq!(
            format_permission_denied(&pd, &Roster::default()),
            "According to the server's configuration, the username bad name is considered invalid."
        );
    }

    #[test]
    fn permission_denied_well_known_types_match_the_original_wording() {
        assert_eq!(
            format_permission_denied(&permission_denied(Some(DenyType::TextTooLong), None, None), &Roster::default()),
            "Denied: Text message too long."
        );
        assert_eq!(
            format_permission_denied(&permission_denied(Some(DenyType::ChannelFull), None, None), &Roster::default()),
            "Channel is full."
        );
    }
}
