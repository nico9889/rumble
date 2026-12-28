//! Channel tree + user roster (PLAN.md STEP 4): folds `ChannelState`/`ChannelRemove`/`UserState`/
//! `UserRemove` deltas from `net::NetEvent` into a queryable tree, and — for *live* updates only, never
//! the initial handshake burst — decides which notification sound (if any) each change should play.
//!
//! The sound-triage logic is a direct port of the original Qt client's decision tree
//! (`MainWindow::msgUserState`/`msgUserRemove` in `mumble/src/mumble/Messages.cpp`), trimmed to just the
//! "which `SoundEvent` fires" decision — the original's log *text* isn't reproduced here (that's
//! STEP 5's chat/log UI), and a few original branches don't apply: plain suppression isn't
//! in this STEP's [`SoundEvent`](crate::sound::SoundEvent) set, and the `pDst == pSrc` ("moved by themselves" vs "moved by a third party") split in
//! the original's channel-move branch only changes log *text*, never the chosen `MsgType`/sound, so it's
//! dropped here without changing behavior.
//!
//! Unlike the original Qt client (a single-threaded event loop where `pSelf == nullptr` during the
//! initial sync burst is the only thing suppressing a flood of `UserJoin` sounds while connecting to a
//! busy server), `librumble`'s handshake already fully separates the initial burst
//! (`HandshakeOutcome::channel_states`/`user_states`, folded via the plain `apply_*` methods below) from
//! the live post-`ServerSync` event stream (folded via the `*_with_sounds` methods) — so there's no
//! interleaving to guard against, and no equivalent of the original's `qmIgnore` counter/
//! `NotificationSoundBlocker` is needed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use mumble_client::blob::BlobUpdate;
use mumble_client::mumble_proto::tcp::{ChannelState, UserRemove, UserState};
use mumble_client::permissions::Permissions;

use crate::net::VoiceTransportState;
use crate::net::listening::apply_listening;
use crate::sound::SoundEvent;
use crate::audio::levels::HeardAs;
use crate::state::{Avatar, Blob, KnownPermissions, Matches, ServerLimits};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    pub id: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub position: i32,
    pub temporary: bool,
    /// 0 stands for the server's own limit.
    pub max_users: u32,
    /// The channels linked with this one directly. Each of them has this one too.
    pub links: BTreeSet<u32>,
    /// Untrusted HTML.
    pub description: Blob<Arc<str>>,
    /// Whether the local user may enter, as far as the server has said (it does since 1.4).
    pub can_enter: Option<bool>,
}

impl Channel {
    fn new(id: u32) -> Self {
        Self {
            id,
            parent: None,
            name: String::new(),
            position: 0,
            temporary: false,
            max_users: 0,
            links: BTreeSet::new(),
            description: Blob::default(),
            can_enter: None,
        }
    }

    /// Whether the server said that the local user may not enter.
    pub fn is_locked(&self) -> bool {
        self.can_enter == Some(false)
    }
}

/// `None` for bytes that are not text, which the protocol does not allow.
fn shared_text(content: &[u8]) -> Option<Arc<str>> {
    std::str::from_utf8(content).ok().map(Arc::from)
}

#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub session: u32,
    pub name: String,
    pub channel_id: u32,
    pub mute: bool,
    pub deaf: bool,
    pub suppress: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub priority_speaker: bool,
    /// Whether the user says that they record what they hear.
    pub recording: bool,
    /// The channels this user listens to without being there, with the volume of each. The server says the volume only
    /// of the local user's own.
    pub listening_channels: BTreeMap<u32, f32>,
    /// The user's picture (`UserState.texture`), shown in place of the generic icon.
    pub avatar: Blob<Avatar>,
    /// What the user says about themselves, as untrusted HTML.
    pub comment: Blob<Arc<str>>,
    /// How the local user hears them, `None` while they are silent. For the local user, how the others do.
    ///
    /// STEP 6b: for the local user, driven by the push-to-talk edge itself; for everyone else, by their
    /// jitter buffer's talk-spurt boundaries
    /// (`JitterBuffer::take_talking_changes`). Not wire state (`UserState` has no such field), so
    /// `apply_user_state` never touches it.
    pub talking: Option<HeardAs>,
    /// STEP 8.1: the user's certificate hash (`UserState.hash` on the wire), `None` for a certificate-less
    /// (anonymous) connection. Keys `state::Settings::local_user_prefs` — Local Mute/Ignore/Nickname are
    /// persisted per certificate, matching the original client's buddy-list-style identity, not per
    /// session (a session id is only valid for the current connection).
    pub cert_hash: Option<String>,
    /// The number of the user's registration on this server, `None` when unregistered. 0 is the SuperUser.
    pub user_id: Option<u32>,
}

impl User {
    /// Whether this is the server's SuperUser, who may do almost anything and whom nobody else may act on.
    pub fn is_superuser(&self) -> bool {
        self.user_id == Some(0)
    }

    fn new(session: u32) -> Self {
        Self {
            session,
            name: String::new(),
            channel_id: 0,
            mute: false,
            deaf: false,
            suppress: false,
            self_mute: false,
            self_deaf: false,
            priority_speaker: false,
            recording: false,
            listening_channels: BTreeMap::new(),
            avatar: Blob::default(),
            comment: Blob::default(),
            talking: None,
            cert_hash: None,
            user_id: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowKind {
    Channel(u32),
    User(u32),
    /// The user `session`, who listens to `channel_id`.
    Listener { session: u32, channel_id: u32 },
}

impl RowKind {
    /// The user the row is about.
    pub fn session(self) -> Option<u32> {
        match self {
            Self::User(session) | Self::Listener { session, .. } => Some(session),
            Self::Channel(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub depth: usize,
    pub kind: RowKind,
}

/// What [`Roster::visible_rows`] leaves out and puts first.
#[derive(Debug, Clone, Copy)]
pub struct RowFilters<'a> {
    pub collapsed: &'a BTreeSet<u32>,
    pub hidden: &'a BTreeSet<u32>,
    pub pinned: &'a BTreeSet<u32>,
    pub empty: EmptyChannels,
    /// What a search found. Nothing else is shown then, not even what matches in a hidden channel, but neither collapsed
    /// nor empty channels keep a match from being seen.
    pub matches: Option<&'a Matches>,
}

/// What happens to the channels with nobody in them or below them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmptyChannels {
    #[default]
    Shown,
    /// Left out, but for pinned ones and `except`, which is the selected one.
    Hidden { except: Option<u32> },
}

impl Default for RowFilters<'_> {
    /// Leaves out nothing.
    fn default() -> Self {
        static NOTHING: BTreeSet<u32> = BTreeSet::new();
        Self { collapsed: &NOTHING, hidden: &NOTHING, pinned: &NOTHING, empty: EmptyChannels::Shown, matches: None }
    }
}

/// A notification sound paired with the human-readable log line that should accompany it (STEP 5.5) —
/// what [`Roster::apply_user_state_with_events`]/[`Roster::apply_user_remove_with_events`] return
/// instead of a bare `SoundEvent`. `message` mirrors the original client's `Log::log` calls in
/// `MainWindow::msgUserState`/`msgUserRemove` (`mumble/src/mumble/Messages.cpp`) — every branch that
/// plays a sound in the original also logs text there, so `message` is `Some` in every case this port
/// produces one; the `Option` exists for forward-compatibility with a future sound-only event, not
/// because any current branch needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterEvent {
    pub sound: SoundEvent,
    pub message: Option<String>,
}

/// The channel tree + user roster, folded from the network bridge's events. `my_session` is `None`
/// until `NetEvent::ServerConnected` arrives — used both to tell "this is me" apart from other users
/// (self-vs-other sound triage) and as the initial-sync guard (mirroring `pSelf == nullptr` in the
/// original, see the module doc).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Roster {
    pub my_session: Option<u32>,
    pub channels: BTreeMap<u32, Channel>,
    pub users: BTreeMap<u32, User>,
    /// WP-R02 part 2: how this connection's voice is sent (the latest `NetEvent::VoiceTransportChanged`),
    /// shown as an icon on the own user row. `None` before the voice path starts and when it is
    /// unavailable; cleared with the rest of the roster on (re)connect and disconnect.
    pub voice_transport: Option<VoiceTransportState>,
    /// What the server lets the local user do, as far as it has said. Read it through [`Self::permissions_in`].
    pub permissions: KnownPermissions,
    pub limits: ServerLimits,
}

impl Roster {
    /// The local user's current channel (STEP 5's chat compose box targets this by default — there's no
    /// per-message target picker yet, matching PLAN.md's STEP 5 scope of "send/receive, scrollback"
    /// without an explicit multi-target routing UI). `None` before the local user's own `UserState`
    /// has arrived (or before `my_session` itself is known).
    pub fn my_channel_id(&self) -> Option<u32> {
        self.users.get(&self.my_session?).map(|u| u.channel_id)
    }

    fn me(&self) -> Option<&User> {
        self.users.get(&self.my_session?)
    }

    /// Whether the local user is registered on this server.
    pub fn i_am_registered(&self) -> bool {
        self.me().is_some_and(|user| user.user_id.is_some())
    }

    /// The HTML of the local user's comment, if there is one and it is in memory.
    pub fn my_comment(&self) -> Option<&Arc<str>> {
        self.me()?.comment.value()
    }

    /// The local user's avatar, if there is one and it is in memory.
    pub fn my_avatar(&self) -> Option<&Avatar> {
        self.me()?.avatar.value()
    }

    /// Whether the local user listens to `channel_id` without being in it.
    pub fn is_listening_to(&self, channel_id: u32) -> bool {
        self.my_listening_volume(channel_id).is_some()
    }

    /// The volume of `channel_id`, if the local user listens to it.
    pub fn my_listening_volume(&self, channel_id: u32) -> Option<f32> {
        self.me()?.listening_channels.get(&channel_id).copied()
    }

    /// Whether `session` listens to `channel_id`.
    pub fn is_listener(&self, session: u32, channel_id: u32) -> bool {
        self.users.get(&session).is_some_and(|user| user.listening_channels.contains_key(&channel_id))
    }

    /// Whether the server can play a listened channel louder or quieter: from Mumble 1.5, whose servers are also the only
    /// ones that have a voice transport to report.
    pub fn has_listening_volumes(&self) -> bool {
        self.voice_transport.is_some()
    }

    /// The local user's permissions in `channel_id`, `None` while the server has not said.
    ///
    /// The server never answers the SuperUser's questions, so theirs are known without asking.
    pub fn permissions_in(&self, channel_id: u32) -> Option<Permissions> {
        if self.i_am_superuser() {
            return Some(Permissions::ALL);
        }
        self.permissions.get(channel_id)
    }

    /// Records the server's answer about `channel_id`. Channels this port has no record of are ignored, so a server
    /// cannot grow the table with made-up ids; the root is accepted before the channel list arrives.
    pub fn apply_permissions(&mut self, channel_id: u32, permissions: Permissions) {
        if channel_id == 0 || self.channels.contains_key(&channel_id) {
            self.permissions.grant(channel_id, permissions);
        }
    }

    /// Whether the server must be asked about `channel_id` now. The caller sends the question.
    #[must_use]
    pub fn start_permission_request(&mut self, channel_id: u32) -> bool {
        !self.i_am_superuser() && self.channels.contains_key(&channel_id) && self.permissions.start_request(channel_id)
    }

    fn i_am_superuser(&self) -> bool {
        self.my_session.and_then(|session| self.users.get(&session)).is_some_and(User::is_superuser)
    }

    /// Silently upserts a `ChannelState` delta — only the fields actually present in `cs` are applied,
    /// per the wire protocol's delta semantics (a later `ChannelState` for the same channel may only
    /// touch `name`, leaving every other field unset). Used for both the initial handshake burst and
    /// every later live `ChannelState` (channel creation/rename/move/link never play a sound, so there's
    /// no `_with_sounds` counterpart — see the module doc).
    pub fn apply_channel_state(&mut self, cs: &ChannelState) {
        let Some(id) = cs.channel_id else { return };
        let channel = self.channels.entry(id).or_insert_with(|| Channel::new(id));
        if cs.parent.is_some() {
            channel.parent = cs.parent;
        }
        if let Some(name) = &cs.name {
            channel.name = name.clone();
        }
        if let Some(position) = cs.position {
            channel.position = position;
        }
        if let Some(temporary) = cs.temporary {
            channel.temporary = temporary;
        }
        if let Some(max_users) = cs.max_users {
            channel.max_users = max_users;
        }
        if cs.can_enter.is_some() {
            channel.can_enter = cs.can_enter;
        }
        let known = channel.description.known();
        channel.description.apply(BlobUpdate::description(cs, known), shared_text);
        if !cs.links.is_empty() {
            for old in channel.links.clone() {
                self.unlink(id, old);
            }
        }
        for removed in &cs.links_remove {
            self.unlink(id, *removed);
        }
        for added in cs.links.iter().chain(&cs.links_add) {
            self.link(id, *added);
        }
    }

    /// The server announces a link, or its end, on one of the two channels only.
    fn link(&mut self, a: u32, b: u32) {
        if a != b {
            for (from, to) in [(a, b), (b, a)] {
                if let Some(channel) = self.channels.get_mut(&from) {
                    channel.links.insert(to);
                }
            }
        }
    }

    fn unlink(&mut self, a: u32, b: u32) {
        for (from, to) in [(a, b), (b, a)] {
            if let Some(channel) = self.channels.get_mut(&from) {
                channel.links.remove(&to);
            }
        }
    }

    /// Removes `channel_id` and its whole subtree — mirrors the original client's own `UserModel::
    /// removeChannel(c, onlyIfUnoccupied=true)` (`UserModel.cpp:1510-1550`), verified against source
    /// rather than assumed: a well-behaved server never sends `ChannelRemove` for a channel that still
    /// has a user anywhere under it (checked recursively there, `ModelItem::iUsers`), and cascades the
    /// removal to every descendant channel when it does apply. Returns `false` (removing nothing) if a
    /// user is found in the subtree, for the caller to treat exactly like the original's own reaction
    /// (`MainWindow::msgChannelRemove`: log a critical error, then disconnect) instead of silently
    /// reparenting orphans or leaving `parent`/`channel_id` fields dangling — this was the actual bug
    /// found in review: the channel entry was removed with no thought for child channels' `parent` or
    /// users' `channel_id` still pointing at it.
    ///
    /// On success returns the removed subtree's ids, so the caller can forget its own per-channel state
    /// (collapse/hide/pin/selection, see [`forget_channels`]). Every user's `listening_channels` is also
    /// stripped of those ids here: the server reuses a temporary channel's id once it's gone (upstream
    /// Mumble PR #7402, commit `4e90a996`, and the listener part of #7517), so a stale entry would make a
    /// user show up as "listening" to an unrelated channel created later with the same id.
    pub fn apply_channel_remove(&mut self, channel_id: u32) -> Option<BTreeSet<u32>> {
        let subtree = self.channel_subtree(channel_id);
        if self.users.values().any(|u| subtree.contains(&u.channel_id)) {
            return None;
        }
        for id in &subtree {
            self.channels.remove(id);
        }
        for channel in self.channels.values_mut() {
            channel.links.retain(|id| !subtree.contains(id));
        }
        for user in self.users.values_mut() {
            user.listening_channels.retain(|id, _| !subtree.contains(id));
        }
        self.permissions.forget(&subtree);
        Some(subtree)
    }

    /// How many channels are under `channel_id`, and how many users in all of them and in the channel itself.
    pub fn contents_of(&self, channel_id: u32) -> (usize, usize) {
        let subtree = self.channel_subtree(channel_id);
        (subtree.len() - 1, self.users.values().filter(|user| subtree.contains(&user.channel_id)).count())
    }

    /// The sub-channels of every channel that has some.
    fn sub_channels(&self) -> HashMap<u32, Vec<&Channel>> {
        let mut sub_channels: HashMap<u32, Vec<&Channel>> = HashMap::new();
        for channel in self.channels.values() {
            if let Some(parent) = channel.parent {
                sub_channels.entry(parent).or_default().push(channel);
            }
        }
        sub_channels
    }

    /// The channels with users, listeners or sub-channels: collapsing one of them hides something.
    pub fn channels_with_contents(&self) -> HashSet<u32> {
        let people = self.users.values().flat_map(|user| user.listening_channels.keys().copied().chain([user.channel_id]));
        people.chain(self.channels.values().filter_map(|channel| channel.parent)).collect()
    }

    /// `channel_id` plus every descendant channel, walked iteratively (an explicit stack, not
    /// recursion) — the channel tree's shape is server-controlled, same pathological-depth concern as
    /// [`Self::rows_from`]'s own doc, so this must not risk a stack overflow either.
    fn channel_subtree(&self, channel_id: u32) -> BTreeSet<u32> {
        let sub_channels = self.sub_channels();
        let mut subtree = BTreeSet::new();
        let mut stack = vec![channel_id];
        while let Some(id) = stack.pop() {
            if !subtree.insert(id) {
                continue; // already visited — cheap guard against a cyclical `parent` chain
            }
            stack.extend(sub_channels.get(&id).into_iter().flatten().map(|channel| channel.id));
        }
        subtree
    }

    /// Silently upserts a `UserState` delta, with no sound triage — used only for the initial handshake
    /// burst (see the module doc). Mirrors the original's `if (!msg.has_name()) return;` guard: a
    /// session never seen before is ignored unless this delta carries a name.
    pub fn apply_user_state(&mut self, us: &UserState) {
        let Some(session) = us.session else { return };
        if !self.users.contains_key(&session) && us.name.is_none() {
            return;
        }
        let user = self.users.entry(session).or_insert_with(|| User::new(session));
        if let Some(name) = &us.name {
            user.name = name.clone();
        }
        if let Some(channel_id) = us.channel_id {
            user.channel_id = channel_id;
        }
        if let Some(v) = us.mute {
            user.mute = v;
        }
        if let Some(v) = us.deaf {
            user.deaf = v;
        }
        if let Some(v) = us.suppress {
            user.suppress = v;
        }
        if let Some(v) = us.self_mute {
            user.self_mute = v;
        }
        if let Some(v) = us.self_deaf {
            user.self_deaf = v;
        }
        if let Some(v) = us.priority_speaker {
            user.priority_speaker = v;
        }
        if let Some(v) = us.recording {
            user.recording = v;
        }
        if let Some(hash) = &us.hash {
            let hash = if hash.is_empty() { None } else { Some(hash.clone()) };
            match &user.cert_hash {
                // Hardening (upstream Mumble PR #7541, commit `1051f779`, a server-side fix): a server
                // only sets `hash` when the client authenticates, but servers without that fix relay a
                // `hash` a client puts in its own `UserState`. Local Mute/Ignore/Volume/Nickname are keyed
                // on it, so accepting a later change would let a locally muted user escape the mute (or
                // borrow someone else's prefs) just by announcing a different hash.
                Some(known) if hash.as_ref() != Some(known) => {
                    tracing::warn!(session, "ignoring a certificate hash change for a session whose hash is already known");
                }
                _ => user.cert_hash = hash,
            }
        }
        if let Some(user_id) = us.user_id {
            // The server writes -1 when a registration is removed.
            user.user_id = Some(user_id).filter(|id| *id != u32::MAX);
        }
        let (avatar, comment) = (user.avatar.known(), user.comment.known());
        user.avatar.apply(BlobUpdate::texture(us, avatar), Avatar::from_bytes);
        user.comment.apply(BlobUpdate::comment(us, comment), shared_text);
        apply_listening(&mut user.listening_channels, us);
    }

    pub fn apply_user_remove(&mut self, session: u32) {
        self.users.remove(&session);
    }

    /// STEP 6b: folds a `NetEvent::TalkingChanged`. Silent no-op for a session this port has no
    /// record of — same "unknown session, don't panic" precedent as [`Self::apply_user_remove`] (a
    /// `TalkingChanged{false}` can plausibly arrive right after the user's own `UserRemove` already
    /// dropped them from `self.users`, e.g. a departure mid-spurt).
    pub fn apply_talking(&mut self, session: u32, talking: Option<HeardAs>) {
        if let Some(user) = self.users.get_mut(&session) {
            user.talking = talking;
        }
    }

    /// Raw display-name lookup, `None` for a session this port has no record of — the primitive every
    /// name lookup in the crate (`event_loop.rs`'s sender resolution, `ui::chat`'s/`ui::roster`'s badges and
    /// rows) should call instead of re-deriving `self.users.get(&session).map(|u| u.name.clone())`.
    /// [`user_name`](Self::user_name) builds this module's own chat-log placeholder text on top.
    pub fn user_display_name(&self, session: u32) -> Option<&str> {
        self.users.get(&session).map(|u| u.name.as_str())
    }

    /// Raw display-name lookup, `None` for a channel id this port has no record of — see
    /// [`user_display_name`](Self::user_display_name)'s doc, same reasoning for channels.
    pub fn channel_display_name(&self, channel_id: u32) -> Option<&str> {
        self.channels.get(&channel_id).map(|c| c.name.as_str())
    }

    /// Display name for a user, falling back to a placeholder for a session this port has no record of
    /// (shouldn't happen for a session named in a delta about to be folded, but a stale/out-of-order
    /// reference elsewhere shouldn't panic or produce an empty string).
    fn user_name(&self, session: u32) -> String {
        self.user_display_name(session).unwrap_or("someone").to_string()
    }

    /// Display name for a channel, falling back to a placeholder for an id this port has no record of.
    fn channel_name(&self, channel_id: u32) -> String {
        self.channel_display_name(channel_id).map(str::to_string).unwrap_or_else(|| format!("channel {channel_id}"))
    }

    /// Display name for a `UserState`/`UserRemove` actor — `None` means server-initiated (no human
    /// actor), matching the original's `Log::formatClientUser(nullptr, ...)` → "the server" fallback
    /// (`mumble/src/mumble/Log.cpp`).
    fn actor_name(&self, actor: Option<u32>) -> String {
        match actor {
            Some(session) => self.user_name(session),
            None => "the server".to_string(),
        }
    }

    /// The channels that hear what is said in `channel_id` through links, also through links of links: the original's
    /// `Channel::allLinks()`, without the channel itself.
    pub fn linked_with(&self, channel_id: u32) -> BTreeSet<u32> {
        let mut linked = BTreeSet::from([channel_id]);
        let mut to_visit = vec![channel_id];
        while let Some(id) = to_visit.pop() {
            // The server can name a channel that it has not announced.
            let Some(channel) = self.channels.get(&id) else { continue };
            to_visit.extend(channel.links.iter().filter(|id| linked.insert(**id)));
        }
        linked.remove(&channel_id);
        linked
    }

    /// `channels` and all those above them.
    pub fn with_channels_above(&self, channels: impl IntoIterator<Item = u32>) -> BTreeSet<u32> {
        let mut all = BTreeSet::new();
        for channel in channels {
            let mut next = Some(channel);
            // What is above a channel that is there already is there too, which also ends a circle.
            while let Some(id) = next.filter(|id| all.insert(*id)) {
                next = self.channels.get(&id).and_then(|channel| channel.parent);
            }
        }
        all
    }

    /// The root, the channels with somebody in them or listening to them, `others`, and all those above one of these.
    fn channels_in_use(&self, others: impl Iterator<Item = u32>) -> BTreeSet<u32> {
        let used = self.users.values().flat_map(|user| user.listening_channels.keys().copied().chain([user.channel_id]));
        self.with_channels_above(used.chain(others).chain([0]))
    }

    /// The others who record in the local user's channel or in one linked with it.
    fn recorders_here(&self) -> BTreeSet<u32> {
        let Some(mine) = self.my_channel_id() else { return BTreeSet::new() };
        let recorders = self.users.values().filter(|user| user.recording && Some(user.session) != self.my_session);
        recorders.filter(|user| self.channel_or_linked(mine, user.channel_id)).map(|user| user.session).collect()
    }

    /// Who is found recording on arrival, for the end of the initial burst.
    pub fn recorders_found(&self) -> Vec<RosterEvent> {
        self.recorders_here().into_iter().map(|session| self.found_recording(session)).collect()
    }

    fn found_recording(&self, session: u32) -> RosterEvent {
        let name = self.actor_name(Some(session));
        RosterEvent { sound: SoundEvent::Recording, message: Some(format!("{name} is recording in this channel.")) }
    }

    /// `true` if `a` and `b` are the same channel, or linked.
    fn channel_or_linked(&self, a: u32, b: u32) -> bool {
        a == b || self.linked_with(a).contains(&b)
    }

    /// The channels where `channel_id` can move, in the order of the tree, each with its depth: not into itself or its
    /// own sub-channels, nor into a temporary channel.
    pub fn possible_parents(&self, channel_id: u32) -> Vec<(u32, usize)> {
        let own = self.channel_subtree(channel_id);
        let filters = RowFilters { hidden: &own, ..Default::default() };
        self.rows_from(vec![0], filters)
            .into_iter()
            .filter_map(|row| match row.kind {
                RowKind::Channel(id) => self.channels.get(&id).filter(|channel| !channel.temporary).map(|_| (id, row.depth)),
                RowKind::User(_) | RowKind::Listener { .. } => None,
            })
            .collect()
    }

    /// Folds a *live* `UserState` delta (post-`ServerSync` only — see the module doc) and returns the
    /// notification sound(s) and matching log line(s), if any, it should trigger — a direct port of
    /// `MainWindow::msgUserState`'s decision tree, including its log text (`mumble/src/mumble/
    /// Messages.cpp`). Was `apply_user_state_with_sounds` (sound only) through STEP 5.4; STEP 5.5 folds
    /// the original's `Log::log(...)` calls into the same branches instead of tracking them separately
    /// (they're gated by the exact same conditions in the original, so a second pass over this decision
    /// tree would just be this one, duplicated).
    pub fn apply_user_state_with_events(&mut self, us: &UserState) -> Vec<RosterEvent> {
        let Some(session) = us.session else { return Vec::new() };
        let existed_before = self.users.contains_key(&session);
        if !existed_before && us.name.is_none() {
            return Vec::new();
        }
        let before = self.users.get(&session).cloned();
        let recorders_before = self.recorders_here();

        self.apply_user_state(us);

        let mut events = Vec::new();
        let Some(my_session) = self.my_session else { return events }; // pre-sync guard, see module doc

        let dst = self.users.get(&session).expect("just folded above").clone();
        let is_dst_self = session == my_session;
        let is_src_self = us.actor == Some(my_session);
        // Whether the *target* moved/toggled themself, i.e. the original's `pDst == pSrc` — distinct
        // from `is_src_self`/`is_dst_self` (which compare each side to *me*), needed for the log text's
        // "X did this to themselves" vs. "X did this to Y" wording in several branches below.
        let acted_on_self = us.actor == Some(session);
        let my_channel = self.users.get(&my_session).map(|u| u.channel_id);
        let old_channel = before.as_ref().map(|u| u.channel_id);

        // 2a (new user) / 2b (channel move of an existing user).
        if !existed_before {
            if my_channel == Some(dst.channel_id) {
                events.push(RosterEvent {
                    sound: SoundEvent::ChannelJoinConnect,
                    message: Some(format!("{} connected and entered channel.", dst.name)),
                });
            } else {
                events.push(RosterEvent { sound: SoundEvent::UserJoin, message: Some(format!("{} connected.", dst.name)) });
            }
        } else if let Some(new_channel) = us.channel_id {
            if Some(new_channel) != old_channel {
                if is_dst_self {
                    if is_src_self {
                        events.push(RosterEvent {
                            sound: SoundEvent::SelfChannelJoin,
                            message: Some(format!("You joined {}.", self.channel_name(new_channel))),
                        });
                    } else {
                        events.push(RosterEvent {
                            sound: SoundEvent::SelfChannelJoinOther,
                            message: Some(format!(
                                "You were moved to {} by {}.",
                                self.channel_name(new_channel),
                                self.actor_name(us.actor)
                            )),
                        });
                    }
                } else if is_src_self {
                    // I moved someone — always logs, even between two channels neither mine.
                    let sound = if Some(new_channel) == my_channel { SoundEvent::ChannelJoin } else { SoundEvent::ChannelLeave };
                    events.push(RosterEvent {
                        sound,
                        message: Some(format!("You moved {} to {}.", dst.name, self.channel_name(new_channel))),
                    });
                } else if Some(new_channel) == my_channel || old_channel == my_channel {
                    // A third party moved into/out of my own channel.
                    let sound = if Some(new_channel) == my_channel { SoundEvent::ChannelJoin } else { SoundEvent::ChannelLeave };
                    let message = if acted_on_self {
                        if Some(new_channel) == my_channel {
                            format!("{} entered channel.", dst.name)
                        } else {
                            format!("{} moved to {}.", dst.name, self.channel_name(new_channel))
                        }
                    } else {
                        let actor = self.actor_name(us.actor);
                        if Some(new_channel) == my_channel {
                            let from = old_channel.map(|c| self.channel_name(c)).unwrap_or_default();
                            format!("{} moved in from {from} by {actor}.", dst.name)
                        } else {
                            format!("{} moved to {} by {actor}.", dst.name, self.channel_name(new_channel))
                        }
                    };
                    events.push(RosterEvent { sound, message: Some(message) });
                }
            }
        }

        // 2c: channel listening add/remove, scoped to "it's me" or "it's my current channel" (strict
        // equality, unlike the mute/deaf family below — the original doesn't expand this to linked
        // channels). `add` dedupes against the pre-fold listening set, matching the original's
        // `isListening` check; `remove` has no equivalent dedupe in the original.
        let was_listening = |channel_id: u32| before.as_ref().is_some_and(|u| u.listening_channels.contains_key(&channel_id));
        for channel_id in &us.listening_channel_add {
            if was_listening(*channel_id) {
                continue;
            }
            if is_dst_self {
                events.push(RosterEvent {
                    sound: SoundEvent::ChannelListeningAdd,
                    message: Some(format!("You started listening to {}.", self.channel_name(*channel_id))),
                });
            } else if my_channel == Some(*channel_id) {
                events.push(RosterEvent {
                    sound: SoundEvent::ChannelListeningAdd,
                    message: Some(format!("{} started listening to your channel.", dst.name)),
                });
            }
        }
        for channel_id in &us.listening_channel_remove {
            if is_dst_self {
                events.push(RosterEvent {
                    sound: SoundEvent::ChannelListeningRemove,
                    message: Some(format!("You stopped listening to {}.", self.channel_name(*channel_id))),
                });
            } else if my_channel == Some(*channel_id) {
                events.push(RosterEvent {
                    sound: SoundEvent::ChannelListeningRemove,
                    message: Some(format!("{} stopped listening to your channel.", dst.name)),
                });
            }
        }

        // 2d: rename, unscoped (any user, anywhere) — silent for a brand-new user, since its saved name
        // already matches (nothing to compare against otherwise).
        if let Some(new_name) = &us.name {
            if let Some(old_name) = before.as_ref().map(|u| &u.name) {
                if !old_name.is_empty() && old_name != new_name {
                    let message = if acted_on_self {
                        format!("{old_name} renamed to {new_name}.")
                    } else {
                        format!("{old_name} renamed to {new_name} by {}.", self.actor_name(us.actor))
                    };
                    events.push(RosterEvent { sound: SoundEvent::UserRenamed, message: Some(message) });
                }
            }
        }

        // 2e: self-mute/self-deafen of *another* user, strictly same-channel (not linked), never for
        // myself — all three sub-cases (mute, deaf, unmute+undeafen) share one sound.
        if (us.self_mute.is_some() || us.self_deaf.is_some()) && !is_dst_self && my_channel == Some(dst.channel_id) {
            let message = if dst.self_mute && dst.self_deaf {
                format!("{} is now muted and deafened.", dst.name)
            } else if dst.self_mute {
                format!("{} is now muted.", dst.name)
            } else {
                format!("{} is now unmuted.", dst.name)
            };
            events.push(RosterEvent { sound: SoundEvent::OtherSelfMute, message: Some(message) });
        }

        // 2g/2h: priority-speaker and server-side mute/deaf/suppress share one "am I involved" gate —
        // same channel, linked channel, or I'm the actor — but *not* the same self/other → sound
        // mapping: priority-speaker distinguishes "I toggled my own" (`YouMuted`) from "someone else
        // toggled mine" (`YouMutedOther`); mute/deaf/suppress collapses both into `YouMuted` whenever
        // I'm the target, regardless of who the actor was.
        let in_scope = is_src_self || my_channel.is_some_and(|mc| self.channel_or_linked(dst.channel_id, mc));

        if us.priority_speaker.is_some() && in_scope {
            // `assumed` reads the *new* value (`us.priority_speaker`) — the original instead reads the
            // (at that point still pre-update) `pDst->bPrioritySpeaker`, i.e. the *old* value; since the
            // update always flips the flag, "new value is true" and "old value was false" are the same
            // condition, so this is equivalent without needing `before`'s own priority-speaker bit.
            let assumed = us.priority_speaker == Some(true);
            let (sound, message) = if acted_on_self && is_src_self {
                let text =
                    if assumed { "You assumed priority speaker status.".to_string() } else { "You revoked your priority speaker status.".to_string() };
                (SoundEvent::YouMuted, text)
            } else if !is_src_self && is_dst_self {
                let actor = self.actor_name(us.actor);
                let text = if assumed { format!("{actor} gave you priority speaker status.") } else { format!("{actor} revoked your priority speaker status.") };
                (SoundEvent::YouMutedOther, text)
            } else if is_src_self && !acted_on_self {
                let text = if assumed {
                    format!("You gave priority speaker status to {}.", dst.name)
                } else {
                    format!("You revoked priority speaker status for {}.", dst.name)
                };
                (SoundEvent::YouMutedOther, text)
            } else if acted_on_self && !is_src_self {
                let actor = self.actor_name(us.actor);
                let text = if assumed { format!("{actor} assumed priority speaker status.") } else { format!("{actor} revoked own priority speaker status.") };
                (SoundEvent::OtherMutedOther, text)
            } else {
                let actor = self.actor_name(us.actor);
                let text = if assumed {
                    format!("{actor} gave priority speaker status to {}.", dst.name)
                } else {
                    format!("{actor} revoked priority speaker status for {}.", dst.name)
                };
                (SoundEvent::OtherMutedOther, text)
            };
            events.push(RosterEvent { sound, message: Some(message) });
        }

        if in_scope {
            let sound = if is_dst_self {
                SoundEvent::YouMuted
            } else if is_src_self {
                SoundEvent::YouMutedOther
            } else {
                SoundEvent::OtherMutedOther
            };
            let actor = self.actor_name(us.actor);

            if us.mute.is_some() || us.deaf.is_some() {
                if us.mute.is_some() && us.deaf.is_some() && dst.mute == dst.deaf {
                    // Both went true ("muted and deafened") or both went false ("unmuted and
                    // undeafened") together: one combined line in the original, one event here too.
                    let message = if is_dst_self {
                        if dst.mute { format!("You were muted and deafened by {actor}.") } else { format!("You were unmuted and undeafened by {actor}.") }
                    } else if is_src_self {
                        if dst.mute { format!("You muted and deafened {}.", dst.name) } else { format!("You unmuted and undeafened {}.", dst.name) }
                    } else if dst.mute {
                        format!("{} muted and deafened by {actor}.", dst.name)
                    } else {
                        format!("{} unmuted and undeafened by {actor}.", dst.name)
                    };
                    events.push(RosterEvent { sound, message: Some(message) });
                } else {
                    if us.mute.is_some() {
                        let message = if is_dst_self {
                            if dst.mute { format!("You were muted by {actor}.") } else { format!("You were unmuted by {actor}.") }
                        } else if is_src_self {
                            if dst.mute { format!("You muted {}.", dst.name) } else { format!("You unmuted {}.", dst.name) }
                        } else if dst.mute {
                            format!("{} muted by {actor}.", dst.name)
                        } else {
                            format!("{} unmuted by {actor}.", dst.name)
                        };
                        events.push(RosterEvent { sound, message: Some(message) });
                    }
                    if us.deaf.is_some() && !dst.deaf {
                        let message = if is_dst_self {
                            format!("You were undeafened by {actor}.")
                        } else if is_src_self {
                            format!("You undeafened {}.", dst.name)
                        } else {
                            format!("{} undeafened by {actor}.", dst.name)
                        };
                        events.push(RosterEvent { sound, message: Some(message) });
                    }
                }
            }
            // Suppress changes that accompany a channel move are silent for other users (the server
            // clears suppress on every move, which would otherwise spam) — but always logged for myself.
            if us.suppress.is_some() && (is_dst_self || us.channel_id.is_none()) {
                let message = if is_dst_self {
                    if dst.suppress {
                        "You were suppressed.".to_string()
                    } else if us.channel_id.is_some() {
                        "You were unsuppressed.".to_string()
                    } else {
                        format!("You were unsuppressed by {actor}.")
                    }
                } else if is_src_self {
                    if dst.suppress { format!("You suppressed {}.", dst.name) } else { format!("You unsuppressed {}.", dst.name) }
                } else if dst.suppress {
                    format!("{} suppressed by {actor}.", dst.name)
                } else {
                    format!("{} unsuppressed by {actor}.", dst.name)
                };
                events.push(RosterEvent { sound, message: Some(message) });
            }
        }

        // The local user's own recording is told by whoever makes it, who knows where the files are.
        for recorder in self.recorders_here().difference(&recorders_before) {
            events.push(if us.recording == Some(true) && *recorder == session && existed_before {
                RosterEvent { sound: SoundEvent::Recording, message: Some(format!("{} started recording.", dst.name)) }
            } else {
                self.found_recording(*recorder)
            });
        }
        if us.recording == Some(false) && recorders_before.contains(&session) {
            events.push(RosterEvent { sound: SoundEvent::Recording, message: Some(format!("{} stopped recording.", dst.name)) });
        }

        events
    }

    /// Folds a *live* `UserRemove` and returns the notification sound plus matching log line — a port
    /// of `MainWindow::msgUserRemove`'s decision tree, including its log text (`mumble/src/mumble/
    /// Messages.cpp`). Was `apply_user_remove_with_sounds` (sound only) through STEP 5.4.
    pub fn apply_user_remove_with_events(&mut self, ur: &UserRemove) -> Vec<RosterEvent> {
        let session = ur.session;
        let before = self.users.get(&session).cloned();
        self.apply_user_remove(session);

        let Some(my_session) = self.my_session else { return Vec::new() };
        let Some(before) = before else { return Vec::new() };

        let is_dst_self = session == my_session;
        let is_src_self = ur.actor == Some(my_session);
        let banned = ur.ban.unwrap_or(false);
        let reason = ur.reason.clone().unwrap_or_default();

        let (sound, message) = if is_dst_self {
            let actor = self.actor_name(ur.actor);
            let message = if banned {
                format!("You were kicked and banned from the server by {actor}: {reason}.")
            } else {
                format!("You were kicked from the server by {actor}: {reason}.")
            };
            (SoundEvent::YouKicked, message)
        } else if ur.actor.is_some() {
            let actor = self.actor_name(ur.actor);
            let sound = if is_src_self { SoundEvent::YouKicked } else { SoundEvent::UserKicked };
            let message = if banned {
                format!("{} was kicked and banned from the server by {actor}: {reason}.", before.name)
            } else {
                format!("{} was kicked from the server by {actor}: {reason}.", before.name)
            };
            (sound, message)
        } else {
            let my_channel = self.users.get(&my_session).map(|u| u.channel_id);
            if my_channel.is_some_and(|mc| self.channel_or_linked(before.channel_id, mc)) {
                (SoundEvent::ChannelLeaveDisconnect, format!("{} left channel and disconnected.", before.name))
            } else {
                (SoundEvent::UserLeave, format!("{} disconnected.", before.name))
            }
        };
        vec![RosterEvent { sound, message: Some(message) }]
    }

    /// Flattens the channel tree into depth-tagged rows for the UI (STEP 4's custom row renderer — see
    /// `ui::roster`), depth-first, each channel's listeners and then its users listed before its sub-channels (mirrors the
    /// original's default `bUserTop = true`, `mumble/src/mumble/Settings.h:245`). `collapsed`/`hidden`/
    /// `pinned` are all UI-owned state (not part of `Roster` itself, so they survive a `set_items`-style
    /// roster refresh): `collapsed` hides a channel's *contents* but keeps its own row; `hidden` (STEP
    /// 8.1's channel context-menu "Hide") skips the channel's row too, recursively, same as if it (and
    /// everything under it) didn't exist; `pinned` (STEP 8.1's "Pin") sorts a channel before its unpinned
    /// siblings, otherwise preserving the normal position/name order.
    pub fn visible_rows(&self, filters: RowFilters) -> Vec<Row> {
        let mut roots: Vec<&Channel> = self.channels.values().filter(|c| c.parent.is_none()).collect();
        roots.sort_by_cached_key(|c| channel_order_key(c, filters.pinned));
        self.rows_from(roots.into_iter().map(|root| root.id).collect(), filters)
    }

    /// The rows of the channels `starts` and of everything below them.
    ///
    /// Iterative (an explicit stack, not recursion): the channel tree's shape is entirely
    /// server-controlled (`apply_channel_state` never validates `parent`/depth), so unbounded
    /// call-stack recursion here would risk a stack overflow on a pathologically deep chain from a
    /// malicious or buggy server. For the same reason no channel is listed twice: one of `starts` can be
    /// below itself.
    ///
    /// Who is where is gathered first, in one pass, so that a channel does not look through all the others.
    ///
    /// Pushing each channel's sorted children in *reverse* onto the stack is what keeps the output
    /// order identical to the naive recursive version: popping (LIFO) then visits them in ascending
    /// order, and each child's whole subtree is fully drained (its own children land on top of the
    /// stack before the next sibling is ever popped) before the next sibling is visited — exactly the
    /// "each channel's users before its sub-channels, one sub-channel's whole subtree before the next"
    /// depth-first shape [`Self::visible_rows`]'s doc describes.
    fn rows_from(&self, starts: Vec<u32>, filters: RowFilters) -> Vec<Row> {
        let in_use = match (filters.matches, filters.empty) {
            (None, EmptyChannels::Hidden { except }) => Some(self.channels_in_use(filters.pinned.iter().copied().chain(except))),
            _ => None,
        };
        let shown = filters.matches.map(|matches| &matches.channels).or(in_use.as_ref());
        let matches = |kind| filters.matches.is_none_or(|matches| matches.rows.contains(&kind));

        let mut sub_channels = self.sub_channels();
        let mut listeners: HashMap<u32, Vec<&User>> = HashMap::new();
        let mut users: HashMap<u32, Vec<&User>> = HashMap::new();
        for user in self.users.values() {
            users.entry(user.channel_id).or_default().push(user);
            for channel_id in user.listening_channels.keys() {
                listeners.entry(*channel_id).or_default().push(user);
            }
        }

        let mut rows = Vec::new();
        let mut listed = HashSet::new();
        let mut stack: Vec<(u32, usize)> = starts.into_iter().rev().map(|id| (id, 0)).collect();
        while let Some((channel_id, depth)) = stack.pop() {
            if filters.hidden.contains(&channel_id) || shown.is_some_and(|shown| !shown.contains(&channel_id)) || !listed.insert(channel_id) {
                continue;
            }
            rows.push(Row { depth, kind: RowKind::Channel(channel_id) });
            if filters.matches.is_none() && filters.collapsed.contains(&channel_id) {
                continue;
            }

            let mut listeners = listeners.remove(&channel_id).unwrap_or_default();
            listeners.sort_by_cached_key(|u| user_order_key(u));
            let listeners = listeners.into_iter().map(|user| RowKind::Listener { session: user.session, channel_id });
            rows.extend(listeners.filter(|kind| matches(*kind)).map(|kind| Row { depth: depth + 1, kind }));

            let mut users = users.remove(&channel_id).unwrap_or_default();
            users.sort_by_cached_key(|u| user_order_key(u));
            let users = users.into_iter().map(|user| RowKind::User(user.session));
            rows.extend(users.filter(|kind| matches(*kind)).map(|kind| Row { depth: depth + 1, kind }));

            let mut children = sub_channels.remove(&channel_id).unwrap_or_default();
            children.sort_by_cached_key(|c| channel_order_key(c, filters.pinned));
            stack.extend(children.into_iter().rev().map(|c| (c.id, depth + 1)));
        }
        rows
    }
}

/// Same sibling order as the original's `Channel::lessThan` (`mumble/src/Channel.cpp:177-182`), minus
/// its locale-aware collation (no such dependency in this workspace yet — plain case-insensitive
/// comparison, case-sensitive tiebreak, is a reasonable approximation; see the STEP 4 summary). A sort
/// key rather than a comparator, so `sort_by_cached_key` lowercases each channel's name once instead of
/// on every pairwise comparison.
fn channel_order_key(c: &Channel, pinned: &BTreeSet<u32>) -> (bool, i32, String, String) {
    // `!pinned.contains(...)`: `false` sorts before `true`, so a pinned channel (the `!...` is `false`)
    // sorts ahead of an unpinned one (`true`) — everything after that first element is the normal
    // position/name tiebreak, unchanged for two channels with the same pinned-ness.
    let (lowercase, name) = channel_name_key(c);
    (!pinned.contains(&c.id), c.position, lowercase, name)
}

/// How channels with the same position are sorted.
pub(super) fn channel_name_key(c: &Channel) -> (String, String) {
    (c.name.to_lowercase(), c.name.clone())
}

/// The original's `User::lessThan` (`mumble/src/User.cpp:20-34`): deliberately *not* locale-aware (the
/// original's own comment: locale-aware comparison of user names would make sort order inconsistent
/// across clients with different locales), case-insensitive first, case-sensitive tiebreak. A sort key
/// for the same `sort_by_cached_key` reason as [`channel_order_key`].
fn user_order_key(u: &User) -> (String, String) {
    (u.name.to_lowercase(), u.name.clone())
}

/// Drops every id in `removed` from per-channel local display state (`sets`: collapsed/hidden/pinned)
/// and clears `selected` if it points at one of them. Session and temporary-channel ids are recycled by
/// the server (upstream Mumble PR #7402, commit `4e90a996`), so state left behind here would silently
/// apply to an unrelated channel that later gets the same id. Kept outside `ui::RosterView` so it's
/// testable without a gpui context.
pub fn forget_channels(removed: &BTreeSet<u32>, sets: &mut [&mut BTreeSet<u32>], selected: &mut Option<RowKind>) {
    for set in sets.iter_mut() {
        set.retain(|id| !removed.contains(id));
    }
    if matches!(selected, Some(RowKind::Channel(id) | RowKind::Listener { channel_id: id, .. }) if removed.contains(id)) {
        *selected = None;
    }
}

/// Session counterpart of [`forget_channels`]: drops `session`'s entry from a per-session map (the
/// view's in-memory prefs for certificate-less users) and clears a selection pointing at that user, so
/// the next user the server hands the recycled session id doesn't inherit either.
pub fn forget_session<T>(session: u32, per_session: &mut BTreeMap<u32, T>, selected: &mut Option<RowKind>) {
    per_session.remove(&session);
    if selected.and_then(RowKind::session) == Some(session) {
        *selected = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_state(session: u32) -> UserState {
        UserState { session: Some(session), ..Default::default() }
    }

    /// The pre-STEP-5.5 sound-triage tests only care about `SoundEvent`, not the log text that now
    /// rides alongside it — this strips `RosterEvent` back down to what they originally asserted on.
    fn sounds_of(events: &[RosterEvent]) -> Vec<SoundEvent> {
        events.iter().map(|e| e.sound).collect()
    }

    /// My own session is 1, in channel 0 ("Root"); channel 1 ("Other") is a sibling-less child of Root.
    fn synced_roster() -> Roster {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() });
        roster.apply_channel_state(&ChannelState {
            channel_id: Some(1),
            parent: Some(0),
            name: Some("Other".into()),
            ..Default::default()
        });
        roster.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), channel_id: Some(0), ..Default::default() });
        roster.my_session = Some(1);
        roster
    }

    #[test]
    fn what_is_known_about_me_follows_my_own_state() {
        let mut roster = Roster { my_session: Some(1), ..Default::default() };
        assert!(!roster.i_am_registered() && roster.my_avatar().is_none(), "not listed yet");
        roster.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), user_id: Some(5), ..Default::default() });
        assert!(!roster.i_am_registered(), "someone else is");
        let texture = Some(crate::state::avatar_test_support::png(4, 4));
        roster.apply_user_state(&UserState { session: Some(1), user_id: Some(6), texture, ..Default::default() });
        assert!(roster.i_am_registered() && roster.my_avatar().is_some());
    }

    #[test]
    fn a_large_avatar_is_announced_then_loaded_by_the_answer() {
        let mut roster = Roster::default();
        let picture = crate::state::avatar::test_support::png(64, 64);
        assert!(picture.len() >= mumble_client::blob::BLOB_INLINE_LIMIT);
        roster.apply_user_state(&UserState { session: Some(1), name: Some("bob".into()), texture_hash: Some(vec![9; 20]), ..Default::default() });
        let avatar = |roster: &mut Roster| roster.users.get_mut(&1).unwrap().avatar.start_request();
        assert!(avatar(&mut roster));
        roster.apply_user_state(&UserState { session: Some(1), texture: Some(picture), ..Default::default() });
        assert_eq!(roster.users[&1].avatar.value().map(Avatar::width), Some(64));
        // Somebody removes it.
        roster.apply_user_state(&UserState { session: Some(1), actor: Some(2), texture: Some(vec![]), ..Default::default() });
        assert!(!roster.users[&1].avatar.exists());
    }

    #[test]
    fn a_session_number_used_again_starts_without_the_old_comment() {
        let mut roster = Roster::default();
        let bob = UserState { session: Some(1), name: Some("bob".into()), comment: Some("hi".into()), ..Default::default() };
        roster.apply_user_state(&bob);
        assert_eq!(roster.users[&1].comment.value().map(|comment| &**comment), Some("hi"));
        roster.apply_user_remove(1);
        roster.apply_user_state(&UserState { session: Some(1), name: Some("eve".into()), ..Default::default() });
        assert!(!roster.users[&1].comment.exists());
    }

    #[test]
    fn a_channel_is_locked_only_once_the_server_says_so() {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(3), name: Some("Staff".into()), ..Default::default() });
        assert!(!roster.channels[&3].is_locked());
        roster.apply_channel_state(&ChannelState { channel_id: Some(3), can_enter: Some(false), ..Default::default() });
        assert!(roster.channels[&3].is_locked());
        roster.apply_channel_state(&ChannelState { channel_id: Some(3), can_enter: Some(true), ..Default::default() });
        assert!(!roster.channels[&3].is_locked());
    }

    #[test]
    fn a_long_channel_description_follows_the_same_steps() {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(3), name: Some("Lobby".into()), description_hash: Some(vec![1; 20]), ..Default::default() });
        assert!(roster.channels.get_mut(&3).unwrap().description.start_request());
        let text = "a".repeat(200);
        roster.apply_channel_state(&ChannelState { channel_id: Some(3), description: Some(text.clone()), ..Default::default() });
        assert_eq!(roster.channels[&3].description.value().map(|text| &**text), Some(text.as_str()));
    }

    #[test]
    fn my_channel_id_reflects_the_local_users_current_channel() {
        assert_eq!(synced_roster().my_channel_id(), Some(0));
    }

    #[test]
    fn a_removed_registration_is_forgotten() {
        let mut roster = synced_roster();
        for (user_id, expected) in [(5, Some(5)), (u32::MAX, None)] {
            roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), user_id: Some(user_id), ..Default::default() });
            assert_eq!(roster.users[&2].user_id, expected);
        }
    }

    #[test]
    fn permissions_are_kept_for_known_channels_and_leave_with_them() {
        let mut roster = synced_roster();
        roster.apply_channel_state(&ChannelState { channel_id: Some(5), parent: Some(0), ..Default::default() });
        roster.apply_permissions(5, Permissions::ENTER);
        roster.apply_permissions(77, Permissions::ENTER);
        assert_eq!(roster.permissions_in(5), Some(Permissions::ENTER));
        assert_eq!(roster.permissions_in(77), None, "a channel nobody has heard of");
        assert!(!roster.start_permission_request(77));

        roster.apply_channel_remove(5);
        roster.apply_channel_state(&ChannelState { channel_id: Some(5), parent: Some(0), ..Default::default() });
        assert_eq!(roster.permissions_in(5), None, "the server reused the id");
        assert!(roster.start_permission_request(5));
    }

    /// The server never answers a `PermissionQuery` of the SuperUser.
    #[test]
    fn the_superuser_is_never_asked_about() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: roster.my_session, user_id: Some(0), ..Default::default() });
        assert_eq!(roster.permissions_in(0), Some(Permissions::ALL));
        assert!(!roster.start_permission_request(0));
    }

    #[test]
    fn my_channel_id_is_none_before_my_session_is_known() {
        assert_eq!(Roster::default().my_channel_id(), None);
    }

    // -- plain (silent) fold ---------------------------------------------------------------------

    #[test]
    fn apply_channel_state_ignores_a_delta_for_an_unrelated_field() {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), position: Some(3), ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Renamed".into()), ..Default::default() });

        let channel = &roster.channels[&0];
        assert_eq!(channel.name, "Renamed");
        assert_eq!(channel.position, 3); // untouched by the second, name-only delta
    }

    #[test]
    fn apply_channel_state_links_add_and_remove_are_incremental() {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), links: vec![1, 2], ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), links_add: vec![3], links_remove: vec![1], ..Default::default() });

        assert_eq!(roster.channels[&0].links, BTreeSet::from([2, 3]));
    }

    #[test]
    fn a_link_has_two_ends_and_leaves_with_either_channel() {
        let mut roster = Roster::default();
        // As after the login: all the channels, then the links of each.
        for id in [0, 1, 2] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent: (id > 0).then_some(0), ..Default::default() });
        }
        roster.apply_channel_state(&ChannelState { channel_id: Some(1), links: vec![2], ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), links: vec![1], ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), links_remove: vec![1], ..Default::default() });
        assert!(!roster.channel_or_linked(1, 2));

        roster.apply_channel_state(&ChannelState { channel_id: Some(1), links_add: vec![2], ..Default::default() });
        assert_eq!(roster.channels[&2].links, BTreeSet::from([1]));
        roster.apply_channel_remove(2);
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), parent: Some(0), ..Default::default() });
        assert!(!roster.channel_or_linked(1, 2), "a new channel with the old number");
    }

    #[test]
    fn links_reach_through_other_channels() {
        let mut roster = Roster::default();
        for id in 0..5 {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent: (id > 0).then_some(0), ..Default::default() });
        }
        for (id, other) in [(1, 2), (2, 3), (3, 1)] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), links_add: vec![other], ..Default::default() });
        }
        assert_eq!(roster.linked_with(1), BTreeSet::from([2, 3]));
        assert_eq!(roster.linked_with(4), BTreeSet::new());

        roster.apply_channel_state(&ChannelState { channel_id: Some(1), links_add: vec![99], ..Default::default() });
        assert_eq!(roster.linked_with(1), BTreeSet::from([2, 3, 99]), "an unknown channel does not end the search");
        assert!(roster.linked_with(2).contains(&3) && roster.linked_with(3).contains(&2));
    }

    #[test]
    fn a_channel_moves_neither_into_itself_nor_into_a_temporary_one() {
        let mut roster = Roster::default();
        for (id, parent, name, temporary) in [(0, None, "Root", false), (1, Some(0), "B", false), (2, Some(1), "In B", false), (3, Some(0), "A", false), (4, Some(3), "Talk", true)] {
            let state = ChannelState { channel_id: Some(id), parent, name: Some(name.into()), temporary: Some(temporary), ..Default::default() };
            roster.apply_channel_state(&state);
        }
        assert_eq!(roster.possible_parents(1), [(0, 0), (3, 1)]);
        assert_eq!(roster.possible_parents(3), [(0, 0), (1, 1), (2, 2)]);
    }

    #[test]
    fn the_contents_of_a_channel_include_those_of_its_sub_channels() {
        let mut roster = Roster::default();
        for (id, parent) in [(0, None), (1, Some(0)), (2, Some(1))] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, max_users: Some(id), ..Default::default() });
        }
        roster.apply_user_state(&UserState { session: Some(1), name: Some("a".into()), channel_id: Some(2), ..Default::default() });
        assert_eq!((roster.contents_of(0), roster.contents_of(1), roster.contents_of(2)), ((2, 1), (1, 1), (0, 1)));
        assert_eq!(roster.channels[&2].max_users, 2);
    }

    #[test]
    fn apply_channel_remove_removes_the_channel() {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), ..Default::default() });
        assert_eq!(roster.apply_channel_remove(0), Some(BTreeSet::from([0])));
        assert!(roster.channels.is_empty());
    }

    #[test]
    fn apply_channel_remove_cascades_to_empty_child_channels() {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(1), parent: Some(0), ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), parent: Some(1), ..Default::default() });

        assert_eq!(roster.apply_channel_remove(0), Some(BTreeSet::from([0, 1, 2])));

        assert!(roster.channels.is_empty(), "removing a channel must cascade to its whole (empty) subtree");
    }

    #[test]
    fn apply_channel_remove_refuses_a_channel_still_occupied_by_a_user() {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), ..Default::default() });
        roster.apply_channel_state(&ChannelState { channel_id: Some(1), parent: Some(0), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(5), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });

        // A user sits in a *descendant* channel, not channel 0 itself — still refused, matching the
        // original's recursive `ModelItem::iUsers` check over the whole subtree, not just the one
        // named channel.
        assert_eq!(roster.apply_channel_remove(0), None, "must refuse removal: a user is still in the subtree");
        assert_eq!(roster.channels.len(), 2, "nothing should be removed when the removal is refused");
    }

    /// Upstream Mumble #7402/#7517: a temporary channel's id is reused once it's gone, so listening to
    /// the old channel must not carry over to a new channel created with the same id.
    #[test]
    fn apply_channel_remove_drops_listeners_so_a_reused_channel_id_starts_clean() {
        let mut roster = synced_roster();
        roster.apply_channel_state(&ChannelState { channel_id: Some(5), parent: Some(0), temporary: Some(true), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(1), listening_channel_add: vec![5, 1], ..Default::default() });

        assert_eq!(roster.apply_channel_remove(5), Some(BTreeSet::from([5])));
        roster.apply_channel_state(&ChannelState { channel_id: Some(5), parent: Some(0), temporary: Some(true), ..Default::default() });

        assert_eq!(roster.users[&1].listening_channels, BTreeMap::from([(1, 1.0)]), "only the unrelated listener survives");
    }

    #[test]
    fn forget_channels_prunes_every_set_and_a_selection_inside_the_removed_subtree() {
        let removed = BTreeSet::from([5, 6]);
        let mut collapsed = BTreeSet::from([1, 5]);
        let mut hidden = BTreeSet::from([6]);
        let mut pinned = BTreeSet::from([2, 6]);
        let mut selected = Some(RowKind::Channel(6));

        forget_channels(&removed, &mut [&mut collapsed, &mut hidden, &mut pinned], &mut selected);

        assert_eq!(collapsed, BTreeSet::from([1]));
        assert!(hidden.is_empty());
        assert_eq!(pinned, BTreeSet::from([2]));
        assert_eq!(selected, None);
    }

    #[test]
    fn forget_channels_keeps_an_unrelated_selection() {
        let mut selected = Some(RowKind::Channel(1));
        forget_channels(&BTreeSet::from([5]), &mut [], &mut selected);
        assert_eq!(selected, Some(RowKind::Channel(1)));
        let mut selected = Some(RowKind::User(5));
        forget_channels(&BTreeSet::from([5]), &mut [], &mut selected);
        assert_eq!(selected, Some(RowKind::User(5)), "a user row with the same number is not a channel");
    }

    #[test]
    fn forget_session_drops_its_prefs_and_its_selection_only() {
        let mut prefs = BTreeMap::from([(7, "muted"), (8, "loud")]);
        let mut selected = Some(RowKind::User(7));
        forget_session(7, &mut prefs, &mut selected);
        assert_eq!(prefs, BTreeMap::from([(8, "loud")]));
        assert_eq!(selected, None);

        let mut selected = Some(RowKind::Channel(8));
        forget_session(8, &mut prefs, &mut selected);
        assert!(prefs.is_empty());
        assert_eq!(selected, Some(RowKind::Channel(8)));
    }

    #[test]
    fn apply_user_state_ignores_an_unnamed_brand_new_session() {
        let mut roster = Roster::default();
        roster.apply_user_state(&UserState { session: Some(5), channel_id: Some(0), ..Default::default() });
        assert!(roster.users.is_empty());
    }

    #[test]
    fn apply_user_state_delta_only_touches_present_fields() {
        let mut roster = Roster::default();
        roster.apply_user_state(&UserState { session: Some(5), name: Some("alice".into()), mute: Some(true), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(5), self_deaf: Some(true), ..Default::default() });

        let user = &roster.users[&5];
        assert_eq!(user.name, "alice");
        assert!(user.mute); // untouched by the second delta
        assert!(user.self_deaf);
    }

    #[test]
    fn a_known_certificate_hash_cannot_be_changed_or_cleared_later() {
        let mut roster = Roster::default();
        roster.apply_user_state(&UserState { session: Some(5), name: Some("alice".into()), hash: Some("aaaa".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(5), hash: Some("bbbb".into()), ..Default::default() });
        assert_eq!(roster.users[&5].cert_hash.as_deref(), Some("aaaa"));
        roster.apply_user_state(&UserState { session: Some(5), hash: Some(String::new()), ..Default::default() });
        assert_eq!(roster.users[&5].cert_hash.as_deref(), Some("aaaa"));
    }

    #[test]
    fn a_certificate_hash_is_accepted_when_none_is_known_yet() {
        let mut roster = Roster::default();
        roster.apply_user_state(&UserState { session: Some(5), name: Some("alice".into()), ..Default::default() });
        assert_eq!(roster.users[&5].cert_hash, None);
        roster.apply_user_state(&UserState { session: Some(5), hash: Some("aaaa".into()), ..Default::default() });
        assert_eq!(roster.users[&5].cert_hash.as_deref(), Some("aaaa"));
        // Re-sending the same hash is not a change.
        roster.apply_user_state(&UserState { session: Some(5), hash: Some("aaaa".into()), ..Default::default() });
        assert_eq!(roster.users[&5].cert_hash.as_deref(), Some("aaaa"));
    }

    #[test]
    fn apply_user_remove_removes_the_user() {
        let mut roster = Roster::default();
        roster.apply_user_state(&UserState { session: Some(5), name: Some("alice".into()), ..Default::default() });
        roster.apply_user_remove(5);
        assert!(roster.users.is_empty());
    }

    // -- visible_rows -----------------------------------------------------------------------------

    #[test]
    fn visible_rows_lists_users_before_sub_channels_and_respects_collapse() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });

        let rows = roster.visible_rows(RowFilters::default());
        assert_eq!(
            rows,
            vec![
                Row { depth: 0, kind: RowKind::Channel(0) },
                Row { depth: 1, kind: RowKind::User(1) },
                Row { depth: 1, kind: RowKind::Channel(1) },
                Row { depth: 2, kind: RowKind::User(2) },
            ]
        );

        let collapsed = BTreeSet::from([1]);
        let rows = roster.visible_rows(RowFilters { collapsed: &collapsed, ..Default::default() });
        assert_eq!(
            rows,
            vec![Row { depth: 0, kind: RowKind::Channel(0) }, Row { depth: 1, kind: RowKind::User(1) }, Row { depth: 1, kind: RowKind::Channel(1) }]
        );
    }

    #[test]
    fn visible_rows_hide_skips_the_channel_and_everything_under_it() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });

        let hidden = BTreeSet::from([1]);
        let rows = roster.visible_rows(RowFilters { hidden: &hidden, ..Default::default() });
        assert_eq!(rows, vec![Row { depth: 0, kind: RowKind::Channel(0) }, Row { depth: 1, kind: RowKind::User(1) }]);
    }

    #[test]
    fn visible_rows_pin_sorts_a_channel_before_its_unpinned_siblings() {
        let mut roster = synced_roster(); // channel 1 ("Other") already a child of Root
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), parent: Some(0), name: Some("Alpha".into()), ..Default::default() });

        // Alphabetically "Alpha" (2) would sort before "Other" (1) — pin 1 to prove pinned wins first.
        let pinned = BTreeSet::from([1]);
        let rows = roster.visible_rows(RowFilters { pinned: &pinned, ..Default::default() });
        let channel_rows: Vec<u32> =
            rows.into_iter().filter_map(|r| match r.kind { RowKind::Channel(id) => Some(id), _ => None }).collect();
        assert_eq!(channel_rows, vec![0, 1, 2], "pinned channel 1 must sort before unpinned channel 2 despite alphabetical order");
    }

    #[test]
    fn visible_rows_orders_users_case_insensitively() {
        let mut roster = synced_roster(); // "me" already in channel 0
        roster.apply_user_state(&UserState { session: Some(2), name: Some("Bob".into()), channel_id: Some(0), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(3), name: Some("Alice".into()), channel_id: Some(0), ..Default::default() });

        let rows = roster.visible_rows(RowFilters::default());
        let user_rows: Vec<u32> = rows
            .into_iter()
            .filter_map(|r| match r.kind {
                RowKind::User(session) => Some(session),
                _ => None,
            })
            .collect();
        assert_eq!(user_rows, vec![3, 2, 1]); // Alice, Bob, me
    }

    #[test]
    fn visible_rows_does_not_stack_overflow_on_a_pathologically_deep_channel_chain() {
        // Nothing in the wire protocol bounds channel-tree depth — `apply_channel_state` never
        // validates `parent` either, so a malicious/buggy server could send a chain this deep for real.
        // A walk that recurses would use one call-stack frame per level, and this depth is well past
        // what the thread's stack holds.
        let mut roster = Roster::default();
        const DEPTH: u32 = 20_000;
        for id in 0..DEPTH {
            let parent = if id == 0 { None } else { Some(id - 1) };
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, ..Default::default() });
        }

        let rows = roster.visible_rows(RowFilters::default());

        assert_eq!(rows.len(), DEPTH as usize, "every channel in the chain must still produce exactly one row");
        assert_eq!(rows.last(), Some(&Row { depth: DEPTH as usize - 1, kind: RowKind::Channel(DEPTH - 1) }), "depth-first order must reach all the way down");
    }

    // -- sound triage: UserState --------------------------------------------------------------------

    #[test]
    fn pre_sync_folds_silently_and_returns_no_sounds() {
        let mut roster = Roster::default(); // my_session still None
        let sounds = roster.apply_user_state_with_events(&UserState { session: Some(5), name: Some("alice".into()), ..Default::default() });
        assert!(sounds.is_empty());
        assert!(roster.users.contains_key(&5)); // still folded
    }

    #[test]
    fn new_user_in_my_channel_plays_channel_join_connect() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_state_with_events(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelJoinConnect]);
    }

    #[test]
    fn new_user_elsewhere_plays_user_join() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_state_with_events(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::UserJoin]);
    }

    #[test]
    fn i_move_myself_plays_self_channel_join() {
        let mut roster = synced_roster();
        let sounds =
            roster.apply_user_state_with_events(&UserState { session: Some(1), actor: Some(1), channel_id: Some(1), ..user_state(1) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::SelfChannelJoin]);
    }

    #[test]
    fn server_moves_me_plays_self_channel_join_other() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_state_with_events(&UserState { channel_id: Some(1), ..user_state(1) }); // no actor: server-initiated
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::SelfChannelJoinOther]);
    }

    #[test]
    fn someone_else_moves_me_plays_self_channel_join_other() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(9), channel_id: Some(1), ..user_state(1) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::SelfChannelJoinOther]);
    }

    #[test]
    fn i_move_another_user_into_my_channel_plays_channel_join() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(1), channel_id: Some(0), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelJoin]);
    }

    #[test]
    fn i_move_another_user_out_of_my_channel_plays_channel_leave() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(1), channel_id: Some(1), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelLeave]);
    }

    #[test]
    fn i_move_another_user_between_two_channels_neither_mine_still_plays_channel_leave() {
        let mut roster = synced_roster();
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), parent: Some(0), name: Some("Third".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(1), channel_id: Some(2), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelLeave]);
    }

    #[test]
    fn third_party_moves_into_my_channel_plays_channel_join() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(9), channel_id: Some(0), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelJoin]);
    }

    #[test]
    fn third_party_moves_between_two_channels_neither_mine_is_silent() {
        let mut roster = synced_roster();
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), parent: Some(0), name: Some("Third".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(9), channel_id: Some(2), ..user_state(2) });
        assert!(sounds.is_empty());
    }

    #[test]
    fn moving_to_the_same_channel_is_silent() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_state_with_events(&UserState { channel_id: Some(0), ..user_state(1) });
        assert!(sounds.is_empty());
    }

    #[test]
    fn rename_plays_user_renamed() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { name: Some("bobby".into()), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::UserRenamed]);
    }

    #[test]
    fn a_brand_new_users_first_name_does_not_play_user_renamed() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_state_with_events(&UserState { name: Some("bob".into()), channel_id: Some(1), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::UserJoin]); // not UserRenamed
    }

    #[test]
    fn other_self_mutes_in_my_channel_plays_other_self_mute() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { self_mute: Some(true), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::OtherSelfMute]);
    }

    #[test]
    fn other_self_mutes_elsewhere_is_silent() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { self_mute: Some(true), ..user_state(2) });
        assert!(sounds.is_empty());
    }

    #[test]
    fn my_own_self_mute_echo_plays_no_other_self_mute_sound() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_state_with_events(&UserState { self_mute: Some(true), ..user_state(1) });
        assert!(sounds.is_empty()); // SelfMute/Unmute is the local-UI-action's job, never the server echo
    }

    #[test]
    fn listening_add_for_myself_plays_channel_listening_add() {
        let mut roster = synced_roster();
        let sounds =
            roster.apply_user_state_with_events(&UserState { listening_channel_add: vec![1], ..user_state(1) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelListeningAdd]);
    }

    #[test]
    fn listening_add_dedupes_against_already_listening() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { listening_channel_add: vec![1], ..user_state(1) });
        let sounds =
            roster.apply_user_state_with_events(&UserState { listening_channel_add: vec![1], ..user_state(1) });
        assert!(sounds.is_empty());
    }

    #[test]
    fn listening_add_for_another_user_to_my_channel_plays_channel_listening_add() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds =
            roster.apply_user_state_with_events(&UserState { listening_channel_add: vec![0], ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelListeningAdd]);
    }

    #[test]
    fn listening_add_for_another_user_to_another_channel_is_silent() {
        let mut roster = synced_roster();
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), parent: Some(0), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds =
            roster.apply_user_state_with_events(&UserState { listening_channel_add: vec![2], ..user_state(2) });
        assert!(sounds.is_empty());
    }

    #[test]
    fn listening_remove_has_no_dedupe_and_plays_channel_listening_remove() {
        let mut roster = synced_roster();
        let sounds =
            roster.apply_user_state_with_events(&UserState { listening_channel_remove: vec![1], ..user_state(1) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelListeningRemove]);
    }

    fn lines_of(events: &[RosterEvent]) -> Vec<&str> {
        events.iter().filter_map(|event| event.message.as_deref()).collect()
    }

    fn recording(session: u32, on: bool) -> UserState {
        UserState { recording: Some(on), actor: Some(session), ..user_state(session) }
    }

    fn moved(session: u32, channel_id: u32) -> UserState {
        UserState { channel_id: Some(channel_id), actor: Some(session), ..user_state(session) }
    }

    #[test]
    fn who_records_near_me_is_told_when_it_starts_stops_or_is_found() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { name: Some("Anna".into()), channel_id: Some(0), ..user_state(2) });
        let events = roster.apply_user_state_with_events(&recording(2, true));
        assert_eq!((lines_of(&events), sounds_of(&events)), (vec!["Anna started recording."], vec![SoundEvent::Recording]));
        assert!(roster.users[&2].recording);
        assert!(roster.apply_user_state_with_events(&recording(2, true)).is_empty(), "said twice");
        assert_eq!(lines_of(&roster.recorders_found()), ["Anna is recording in this channel."]);

        roster.apply_user_state_with_events(&moved(1, 1));
        assert!(roster.recorders_found().is_empty());
        let back = roster.apply_user_state_with_events(&moved(1, 0));
        assert_eq!(lines_of(&back), ["You joined Root.", "Anna is recording in this channel."]);
        assert_eq!(lines_of(&roster.apply_user_state_with_events(&recording(2, false))), ["Anna stopped recording."]);
        assert!(!roster.users[&2].recording);
    }

    #[test]
    fn who_records_elsewhere_is_told_only_in_a_linked_channel_or_on_entering() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { name: Some("Anna".into()), channel_id: Some(1), ..user_state(2) });
        assert!(roster.apply_user_state_with_events(&recording(2, true)).is_empty());
        let enters = roster.apply_user_state_with_events(&moved(2, 0));
        assert_eq!(lines_of(&enters), ["Anna entered channel.", "Anna is recording in this channel."]);
        assert_eq!(lines_of(&roster.apply_user_state_with_events(&moved(2, 1))), ["Anna moved to Other."]);
        assert!(roster.apply_user_state_with_events(&recording(2, false)).is_empty());
        roster.channels.get_mut(&0).unwrap().links.insert(1);
        roster.channels.get_mut(&1).unwrap().links.insert(0);
        assert_eq!(lines_of(&roster.apply_user_state_with_events(&recording(2, true))), ["Anna started recording."]);
    }

    #[test]
    fn my_own_recording_is_marked_and_not_told() {
        let mut roster = synced_roster();
        assert!(roster.apply_user_state_with_events(&recording(1, true)).is_empty());
        assert!(roster.users[&1].recording);
    }

    #[test]
    fn priority_speaker_i_toggle_my_own_plays_you_muted() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(1), priority_speaker: Some(true), ..user_state(1) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouMuted]);
    }

    #[test]
    fn priority_speaker_i_toggle_someone_elses_plays_you_muted_other() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds =
            roster.apply_user_state_with_events(&UserState { actor: Some(1), priority_speaker: Some(true), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouMutedOther]);
    }

    #[test]
    fn priority_speaker_someone_toggles_mine_plays_you_muted_other() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), channel_id: Some(0), ..Default::default() });
        let sounds =
            roster.apply_user_state_with_events(&UserState { actor: Some(9), priority_speaker: Some(true), ..user_state(1) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouMutedOther]);
    }

    #[test]
    fn priority_speaker_third_party_toggles_another_third_party_in_my_channel_plays_other_muted_other() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), channel_id: Some(0), ..Default::default() });
        let sounds =
            roster.apply_user_state_with_events(&UserState { actor: Some(9), priority_speaker: Some(true), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::OtherMutedOther]);
    }

    #[test]
    fn mute_and_deafen_together_going_true_plays_one_sound() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds =
            roster.apply_user_state_with_events(&UserState { actor: Some(1), mute: Some(true), deaf: Some(true), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouMutedOther]);
    }

    #[test]
    fn mute_and_deafen_together_going_false_plays_one_sound() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState {
            session: Some(2),
            name: Some("bob".into()),
            channel_id: Some(0),
            mute: Some(true),
            deaf: Some(true),
            ..Default::default()
        });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(1), mute: Some(false), deaf: Some(false), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouMutedOther]);
    }

    #[test]
    fn mute_true_with_deaf_explicitly_undone_plays_two_sounds() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState {
            session: Some(2),
            name: Some("bob".into()),
            channel_id: Some(0),
            deaf: Some(true),
            ..Default::default()
        });
        // Server sets mute=true while also clearing a pre-existing deaf=true: two log-worthy changes.
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(1), mute: Some(true), deaf: Some(false), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouMutedOther, SoundEvent::YouMutedOther]);
    }

    #[test]
    fn mute_out_of_scope_is_silent() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(9), mute: Some(true), ..user_state(2) });
        assert!(sounds.is_empty());
    }

    #[test]
    fn mute_in_a_linked_channel_is_in_scope() {
        let mut roster = synced_roster();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), links_add: vec![1], ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(9), mute: Some(true), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::OtherMutedOther]);
    }

    #[test]
    fn suppress_on_myself_logs_even_with_a_channel_change() {
        let mut roster = synced_roster();
        let sounds =
            roster.apply_user_state_with_events(&UserState { channel_id: Some(1), suppress: Some(true), ..user_state(1) });
        // channel-move (SelfChannelJoinOther) and suppress (YouMuted) both fire from this one delta.
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::SelfChannelJoinOther, SoundEvent::YouMuted]);
    }

    #[test]
    fn suppress_on_another_user_with_a_channel_change_is_silent() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState {
            actor: Some(1),
            channel_id: Some(1),
            suppress: Some(true),
            ..user_state(2)
        });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelLeave]); // suppress itself stays silent
    }

    #[test]
    fn suppress_on_another_user_without_a_channel_change_logs() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds = roster.apply_user_state_with_events(&UserState { actor: Some(1), suppress: Some(true), ..user_state(2) });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouMutedOther]);
    }

    // -- sound triage: UserRemove -------------------------------------------------------------------

    #[test]
    fn i_am_kicked_plays_you_kicked() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_remove_with_events(&UserRemove { session: 1, actor: Some(9), ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouKicked]);
    }

    #[test]
    fn i_kick_someone_plays_you_kicked() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds = roster.apply_user_remove_with_events(&UserRemove { session: 2, actor: Some(1), ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::YouKicked]);
    }

    #[test]
    fn third_party_kicks_third_party_plays_user_kicked() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), channel_id: Some(0), ..Default::default() });
        let sounds = roster.apply_user_remove_with_events(&UserRemove { session: 2, actor: Some(9), ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::UserKicked]);
    }

    #[test]
    fn ban_does_not_change_the_sound() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), channel_id: Some(0), ..Default::default() });
        let sounds =
            roster.apply_user_remove_with_events(&UserRemove { session: 2, actor: Some(9), ban: Some(true), ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::UserKicked]);
    }

    #[test]
    fn voluntary_disconnect_from_my_channel_plays_channel_leave_disconnect() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let sounds = roster.apply_user_remove_with_events(&UserRemove { session: 2, ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::ChannelLeaveDisconnect]);
    }

    #[test]
    fn voluntary_disconnect_elsewhere_plays_user_leave() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let sounds = roster.apply_user_remove_with_events(&UserRemove { session: 2, ..Default::default() });
        assert_eq!(sounds_of(&sounds), vec![SoundEvent::UserLeave]);
    }

    #[test]
    fn removing_an_unknown_session_is_silent_and_does_not_panic() {
        let mut roster = synced_roster();
        let sounds = roster.apply_user_remove_with_events(&UserRemove { session: 99, actor: Some(1), ..Default::default() });
        assert!(sounds.is_empty());
    }

    #[test]
    fn apply_talking_sets_and_clears_the_flag() {
        let mut roster = synced_roster();
        roster.apply_talking(1, Some(HeardAs::Speech));
        assert!(roster.users.get(&1).unwrap().talking.is_some());

        roster.apply_talking(1, None);
        assert!(!roster.users.get(&1).unwrap().talking.is_some());
    }

    #[test]
    fn apply_talking_on_an_unknown_session_is_silent_and_does_not_panic() {
        let mut roster = synced_roster();
        roster.apply_talking(99, Some(HeardAs::Speech));
        assert!(!roster.users.contains_key(&99));
    }

    #[test]
    fn user_remove_before_sync_is_silent() {
        let mut roster = Roster::default();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        let sounds = roster.apply_user_remove_with_events(&UserRemove { session: 2, actor: Some(1), ..Default::default() });
        assert!(sounds.is_empty());
        assert!(!roster.users.contains_key(&2)); // still folded
    }

    // -- log message text (STEP 5.5) -----------------------------------------------------------------
    //
    // The sound-triage tests above only ever check `sounds_of(&events)`; these check `.message`
    // against the original client's exact wording (`Messages.cpp`) for one representative case per
    // category, rather than re-testing every branch's sound *and* text (the sound side is already
    // covered above, and the text follows the identical branch conditions — see this function's doc).

    fn messages_of(events: &[RosterEvent]) -> Vec<String> {
        events.iter().filter_map(|e| e.message.clone()).collect()
    }

    #[test]
    fn new_user_message_text() {
        let mut roster = synced_roster();
        let events = roster.apply_user_state_with_events(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        assert_eq!(messages_of(&events), vec!["bob connected and entered channel."]);

        let mut roster = synced_roster();
        let events = roster.apply_user_state_with_events(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        assert_eq!(messages_of(&events), vec!["bob connected."]);
    }

    #[test]
    fn self_channel_move_message_text() {
        let mut roster = synced_roster();
        let events =
            roster.apply_user_state_with_events(&UserState { session: Some(1), actor: Some(1), channel_id: Some(1), ..user_state(1) });
        assert_eq!(messages_of(&events), vec!["You joined Other."]);

        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(9), channel_id: Some(1), ..user_state(1) });
        assert_eq!(messages_of(&events), vec!["You were moved to Other by admin."]);
    }

    #[test]
    fn i_move_another_user_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(1), channel_id: Some(0), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["You moved bob to Root."]);
    }

    #[test]
    fn third_party_enters_my_channel_by_themselves_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let events =
            roster.apply_user_state_with_events(&UserState { actor: Some(2), channel_id: Some(0), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["bob entered channel."]);
    }

    #[test]
    fn third_party_moved_into_my_channel_by_someone_else_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events =
            roster.apply_user_state_with_events(&UserState { actor: Some(9), channel_id: Some(0), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["bob moved in from Other by admin."]);
    }

    #[test]
    fn rename_message_text_with_and_without_a_third_party_actor() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        // Renamed by an actor other than themselves.
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(1), name: Some("bobby".into()), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["bob renamed to bobby by me."]);

        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        // Renamed by themselves (actor == target).
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(2), name: Some("bobby".into()), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["bob renamed to bobby."]);
    }

    #[test]
    fn other_self_mute_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { self_mute: Some(true), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["bob is now muted."]);
    }

    #[test]
    fn priority_speaker_message_text_for_each_of_the_five_relationships() {
        // 1) I toggle my own.
        let mut roster = synced_roster();
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(1), priority_speaker: Some(true), ..user_state(1) });
        assert_eq!(messages_of(&events), vec!["You assumed priority speaker status."]);

        // 2) Someone else toggles mine.
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(9), priority_speaker: Some(true), ..user_state(1) });
        assert_eq!(messages_of(&events), vec!["admin gave you priority speaker status."]);

        // 3) I toggle someone else's.
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(1), priority_speaker: Some(true), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["You gave priority speaker status to bob."]);

        // 4) A third party toggles their own, in my channel.
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(2), priority_speaker: Some(true), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["bob assumed priority speaker status."]);

        // 5) A third party toggles another third party's, both in my channel.
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(9), priority_speaker: Some(true), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["admin gave priority speaker status to bob."]);
    }

    #[test]
    fn mute_message_text_for_each_of_the_three_relationships() {
        // Target == me.
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(9), mute: Some(true), ..user_state(1) });
        assert_eq!(messages_of(&events), vec!["You were muted by admin."]);

        // Actor == me.
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(1), mute: Some(true), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["You muted bob."]);

        // Neither me — third party on third party in my channel.
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events = roster.apply_user_state_with_events(&UserState { actor: Some(9), mute: Some(true), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["bob muted by admin."]);
    }

    #[test]
    fn mute_and_deafen_together_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        let events =
            roster.apply_user_state_with_events(&UserState { actor: Some(1), mute: Some(true), deaf: Some(true), ..user_state(2) });
        assert_eq!(messages_of(&events), vec!["You muted and deafened bob."]);
    }

    #[test]
    fn suppress_message_text() {
        let mut roster = synced_roster();
        // Also moves channel in the same delta (mirrors `suppress_on_myself_logs_even_with_a_channel_
        // change` above) — both the move and the suppress produce their own event/message.
        let events = roster.apply_user_state_with_events(&UserState { channel_id: Some(1), suppress: Some(true), ..user_state(1) });
        assert_eq!(messages_of(&events), vec!["You were moved to Other by the server.", "You were suppressed."]);
    }

    #[test]
    fn empty_channels_are_left_out_but_for_those_of_use() {
        let mut roster = synced_roster();
        for (id, parent) in [(10, 0), (11, 10), (12, 11), (20, 0), (21, 20), (30, 0), (40, 0), (50, 0)] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent: Some(parent), name: Some(format!("c{id}")), ..Default::default() });
        }
        roster.apply_user_state(&UserState { name: Some("bob".into()), channel_id: Some(11), ..user_state(2) });
        roster.apply_user_state(&UserState { listening_channel_add: vec![40], ..user_state(2) });
        let pinned = BTreeSet::from([21]);
        let filters = RowFilters { pinned: &pinned, empty: EmptyChannels::Hidden { except: Some(30) }, ..Default::default() };
        let channels: BTreeSet<u32> = roster.visible_rows(filters).iter().filter_map(|row| match row.kind {
            RowKind::Channel(id) => Some(id),
            RowKind::User(_) | RowKind::Listener { .. } => None,
        }).collect();
        let own = roster.my_channel_id().expect("the local user is there");
        // Bob's and the one above, the pinned one and the one above, the selected one, and the one Bob listens to.
        assert_eq!(channels, BTreeSet::from([0, own, 10, 11, 20, 21, 30, 40]));
    }

    #[test]
    fn listeners_come_before_the_users_of_a_channel_and_are_gone_with_either() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { name: Some("bob".into()), channel_id: Some(1), ..user_state(2) });
        roster.apply_user_state(&UserState { listening_channel_add: vec![1], ..user_state(1) });
        let filters = RowFilters::default();
        let listener = RowKind::Listener { session: 1, channel_id: 1 };
        let rows: Vec<RowKind> = roster.visible_rows(filters).iter().map(|row| row.kind).collect();
        let at = rows.iter().position(|row| *row == listener).expect("the listener has a row");
        assert_eq!((rows[at - 1], rows[at + 1]), (RowKind::Channel(1), RowKind::User(2)));

        for forget in [
            (|selected| forget_channels(&BTreeSet::from([1]), &mut [], selected)) as fn(&mut Option<RowKind>),
            |selected| forget_session(1, &mut BTreeMap::<u32, ()>::new(), selected),
        ] {
            let mut selected = Some(listener);
            forget(&mut selected);
            assert_eq!(selected, None);
        }
    }

    #[test]
    fn listening_add_message_text() {
        let mut roster = synced_roster();
        let events = roster.apply_user_state_with_events(&UserState { listening_channel_add: vec![1], ..user_state(1) });
        assert_eq!(messages_of(&events), vec!["You started listening to Other."]);
    }

    #[test]
    fn kicked_without_ban_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events =
            roster.apply_user_remove_with_events(&UserRemove { session: 2, actor: Some(9), reason: Some("spam".into()), ..Default::default() });
        assert_eq!(messages_of(&events), vec!["bob was kicked from the server by admin: spam."]);
    }

    #[test]
    fn kicked_and_banned_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), ..Default::default() });
        roster.apply_user_state(&UserState { session: Some(9), name: Some("admin".into()), ..Default::default() });
        let events = roster.apply_user_remove_with_events(&UserRemove {
            session: 2,
            actor: Some(9),
            reason: Some("abuse".into()),
            ban: Some(true),
            ..Default::default()
        });
        assert_eq!(messages_of(&events), vec!["bob was kicked and banned from the server by admin: abuse."]);
    }

    #[test]
    fn voluntary_disconnect_message_text() {
        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(0), ..Default::default() });
        let events = roster.apply_user_remove_with_events(&UserRemove { session: 2, ..Default::default() });
        assert_eq!(messages_of(&events), vec!["bob left channel and disconnected."]);

        let mut roster = synced_roster();
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(1), ..Default::default() });
        let events = roster.apply_user_remove_with_events(&UserRemove { session: 2, ..Default::default() });
        assert_eq!(messages_of(&events), vec!["bob disconnected."]);
    }

    /// The rows, found by looking through everybody for each channel.
    fn expected_rows(roster: &Roster, id: u32, depth: usize, filters: RowFilters, shown: Option<&BTreeSet<u32>>, rows: &mut Vec<Row>) {
        if filters.hidden.contains(&id) || shown.is_some_and(|shown| !shown.contains(&id)) {
            return;
        }
        rows.push(Row { depth, kind: RowKind::Channel(id) });
        if filters.matches.is_none() && filters.collapsed.contains(&id) {
            return;
        }
        let mut users: Vec<&User> = roster.users.values().collect();
        users.sort_by_key(|user| user_order_key(user));
        let listeners = users.iter().filter(|user| user.listening_channels.contains_key(&id)).map(|user| RowKind::Listener { session: user.session, channel_id: id });
        let present = users.iter().filter(|user| user.channel_id == id).map(|user| RowKind::User(user.session));
        let found = |kind: &RowKind| filters.matches.is_none_or(|matches| matches.rows.contains(kind));
        rows.extend(listeners.chain(present).filter(found).map(|kind| Row { depth: depth + 1, kind }));
        let mut below: Vec<&Channel> = roster.channels.values().filter(|channel| channel.parent == Some(id)).collect();
        below.sort_by_key(|channel| channel_order_key(channel, filters.pinned));
        for channel in below {
            expected_rows(roster, channel.id, depth + 1, filters, shown, rows);
        }
    }

    #[test]
    fn the_rows_are_those_of_each_channel_in_turn_whatever_is_left_out() {
        // Numbers without a pattern, but the same at each run.
        let mut seed = 1_u32;
        let mut pick = move |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % below
        };
        for _ in 0..30 {
            let mut roster = Roster { my_session: Some(0), ..Default::default() };
            for id in 0..25 {
                // A few more channels without one above, and a few below one that nobody has heard of.
                let parent = if id == 0 || pick(10) == 0 { None } else if pick(10) == 0 { Some(99) } else { Some(pick(id)) };
                let name = Some(format!("{}{}", ["a", "B", "c"][pick(3) as usize], pick(4)));
                roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, name, position: Some(pick(3) as i32), ..Default::default() });
            }
            for session in 0..30 {
                let name = Some(format!("{}{}", ["x", "Y"][pick(2) as usize], pick(9)));
                roster.apply_user_state(&UserState { session: Some(session), name, channel_id: Some(pick(27)), ..Default::default() });
                if pick(3) == 0 {
                    roster.users.get_mut(&session).unwrap().listening_channels = (0..pick(4)).map(|_| (pick(27), 1.0)).collect();
                }
            }
            let mut some = |count| (0..count).map(|_| pick(25)).collect::<BTreeSet<u32>>();
            let (collapsed, hidden, pinned) = (some(4), some(2), some(3));
            let matches = crate::state::find(&roster, "1", |_| None);
            let nothing_left_out = RowFilters::default();
            let some_left_out = RowFilters { collapsed: &collapsed, hidden: &hidden, pinned: &pinned, ..Default::default() };
            let without_empty = RowFilters { empty: EmptyChannels::Hidden { except: Some(7) }, ..some_left_out };
            let searching = RowFilters { matches: matches.as_ref(), ..some_left_out };
            for filters in [nothing_left_out, some_left_out, without_empty, searching] {
                let in_use = roster.channels_in_use(filters.pinned.iter().copied().chain([7]));
                let shown = match (filters.matches, filters.empty) {
                    (Some(matches), _) => Some(&matches.channels),
                    (None, EmptyChannels::Hidden { .. }) => Some(&in_use),
                    (None, EmptyChannels::Shown) => None,
                };
                let mut roots: Vec<&Channel> = roster.channels.values().filter(|channel| channel.parent.is_none()).collect();
                roots.sort_by_key(|channel| channel_order_key(channel, filters.pinned));
                let mut expected = Vec::new();
                for root in roots {
                    expected_rows(&roster, root.id, 0, filters, shown, &mut expected);
                }
                assert_eq!(roster.visible_rows(filters), expected, "{filters:?}");
            }
        }
    }

    #[test]
    fn a_channel_below_itself_does_not_make_the_walk_endless() {
        let mut roster = synced_roster();
        roster.apply_channel_state(&ChannelState { channel_id: Some(2), name: Some("Mine".into()), parent: Some(0), ..Default::default() });
        // The root is now below "Other", which is below the root.
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), parent: Some(1), ..Default::default() });
        assert_eq!(roster.possible_parents(2), [(0, 0), (1, 1)]);
        assert_eq!(roster.contents_of(0), (2, 1));
        assert!(roster.visible_rows(RowFilters::default()).is_empty(), "there is no channel to start from");
    }

    #[test]
    fn a_channel_has_contents_with_a_user_a_listener_or_a_sub_channel() {
        let mut roster = synced_roster();
        for id in [2, 3, 4] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent: Some(1), ..Default::default() });
        }
        roster.apply_user_state(&UserState { session: Some(2), name: Some("bob".into()), channel_id: Some(2), listening_channel_add: vec![3], ..Default::default() });
        assert_eq!(roster.channels_with_contents(), HashSet::from([0, 1, 2, 3]));
    }
}
