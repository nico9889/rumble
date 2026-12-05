# STEP 4 — Channel tree & user list

Status: **done**.

## Design decisions (chat session before implementation)

Unlike STEP 3 (a single line in `PLAN.md`), this STEP was already described in some
detail (sound list included), but left open non-trivial design choices. Three explicit decisions
made with the user before writing code:

1. **Tree widget**: custom component (flatten of `Roster` into rows with `depth`, rendered on
   `gpui::uniform_list`), not `gpui-component`'s `Tree` widget. Reason: `Tree`'s expand/collapse
   state lives inside its `TreeItem`s and is lost on every `set_items` (i.e. on every update
   from the server); selection is by flat index, not by stable id; a click on the row does
   selection *and* toggle-expand together, whereas here we need click=select / double click=enter the
   channel. See `ui/roster.rs`'s module doc for the details.
2. **`PermissionDenied`**: decided to decode it right away in `librumble` (not defer to STEP 5)
   since the user confirmed that `librumble` remains modifiable to fill gaps not yet
   covered — no new direct dependency for `rumble` (the `mumble_proto::tcp::
   PermissionDenied` type was already reachable via `mumble_client::mumble_proto`).
3. **Mute/deafen**: included in this STEP (two buttons in the toolbar above the tree), not deferred
   to STEP 9 — they cover 4 of the sounds listed by `PLAN.md` for this STEP.

## Unexpected discovery: `librumble` git history missing

Before committing, `git log`/`git status` in `librumble/` revealed **zero commits**
(empty `.git/objects`, no branch/reflog) even though `porting/STEP_1.md`..`STEP_8.md` describe
each step as "done" with commits. The files on disk are intact — only the git history is missing. It cannot be
determined from here whether it was never committed or whether `.git` was reset afterwards.
Agreed with the user: **a single initial commit** capturing the current state (STEP 1-8 +
the addition of `PermissionDenied` from this STEP) instead of faking a per-STEP history that cannot be
faithfully reconstructed. Also recorded in project memory for future sessions.

## What was implemented

- **`librumble` — `message::Message::PermissionDenied`** (`crates/mumble-client/src/message.rs`):
  new decoded variant (it used to be an undecoded `Message::Other`), with a round-trip test.
  No new dependency (already transitive via `mumble_proto`).
- **`net::bridge`** (`crates/rumble/src/net/bridge.rs`):
  - `NetEvent` extended: `ServerConnected` now carries `{ session: u32 }` (from `HandshakeOutcome::session`,
    needed by the state to tell "me" apart from other users); new variants `ChannelState`,
    `ChannelRemove`, `UserState`, `UserRemove`, `PermissionDenied`, and **`InitialSyncComplete`** — an
    explicit boundary marker that did not exist in the initial design: without it, the
    consumer would have no way to tell the initial handshake burst (to be folded
    silently) from subsequent live updates (to be folded with sound triage), since both
    arrive with the same `NetEvent` variants. Emitted by `drive_connection` right after
    replaying `HandshakeOutcome::channel_states`/`user_states`, before the live `next_event` loop.
  - `ConnectionCommand` (`MoveToChannel`/`SetSelfMute`/`SetSelfDeaf`) + three new public methods on
    `NetworkBridge`: since `mumble_client::Connection` does not expose dedicated business-logic
    commands (by design, §10 of `PORTING.md`), `drive_connection` builds and sends the `UserState`
    deltas itself via `Connection::send_raw`. `command_loop` drains the leftover commands of a
    previous connection before starting a new one (prevents an "in flight" command for a
    just-aborted connection from ending up applied to the next one).
- **`state::roster`** (`crates/rumble/src/state/roster.rs`, new): `Channel`/`User`/`Roster` with
  delta fold (`apply_channel_state`/`apply_channel_remove`/`apply_user_state`/`apply_user_remove`,
  silent, used both for the initial burst and for live `ChannelState`/
  `ChannelRemove` updates, which never emit sounds) and "sound-aware" fold
  (`apply_user_state_with_sounds`/`apply_user_remove_with_sounds`, only for live updates) —
  a direct port of the decision tree of `MainWindow::msgUserState`/`msgUserRemove`
  (`mumble/src/mumble/Messages.cpp`), read line by line from the original source (not from the
  comments in the `.proto`). `visible_rows(collapsed)` flattens the tree into rows with `depth`, with channel/user ordering
  mirroring the original `Channel::lessThan`/`User::lessThan` (see "Deviations").
- **`sound::SoundEvent`**: extended with all 23 STEP 4 events listed by `PLAN.md` (except
  `Warning`/`Information`/`CriticalError`/`DebugInfo`, see "Deviations").
- **`ui::roster::RosterView`** (`crates/rumble/src/ui/roster.rs`, new): custom component (see
  decision 1) — mute/deafen toolbar + virtualized list (`gpui::uniform_list`) of
  channel/user rows with depth indentation, selection by stable id (not index), double click
  on a channel to enter it (`NetworkBridge::move_to_channel`).
- **`main.rs`**: new field `roster: Entity<RosterView>` on `RumbleWindow`; the network event loop
  tracks `initial_sync_done` (flips to `false` on every new `ServerConnected`, to `true` on
  `InitialSyncComplete`) to choose between silent fold and "sound-aware" fold; the sounds returned by the
  fold are played together with the fixed ones (`ServerConnected`/`ServerDisconnected`/
  `PermissionDenied`). `SoundEngine` is now `Rc<Option<SoundEngine>>`, shared between this loop and
  `RosterView` (which uses it for the optimistic mute/deafen sounds, triggered by the click itself — see
  below — not by the server's echo).

## Deviations from the plan

- **Sounds not wired up in this STEP**: `Warning`/`Information`/`CriticalError`/`DebugInfo`. In the
  original client they are generic log severities used in dozens of unrelated places
  (certificate errors, configuration warnings, …), none of which exists yet in `rumble` —
  consistent with `PLAN.md`'s own wording for this STEP, "as the relevant event
  becomes available".
- **Optimistic mute/deafen**: `SelfMute`/`SelfUnmute`/`SelfDeaf`/`SelfUndeaf` never arrive
  from the server's echo in the original — they start from the click itself
  (`MainWindow::on_qaAudioMute_triggered`/`on_qaAudioDeaf_triggered`,
  `mumble/src/mumble/MainWindow.cpp:2789-2850`). The exact cross-interaction was ported as well:
  unmuting while deafened unmutes *and* undeafens together (plays `SelfUndeaf`, not `SelfUnmute`);
  deafening also forces mute (always plays `SelfDeaf`); undeafening does **not** automatically unmute
  (the original leaves the user muted until they separately press the mute button).
- **`Recording`**: not implemented — out of scope for v1 (STEP 13 of `PLAN.md`), so not tracked either
  as a sound or as a field read (the proto field `recording` is not stored in `User` anyway).
- **Channel ordering**: same logic as `Channel::lessThan` (position if different among siblings,
  otherwise name) but with case-insensitive name comparison instead of `QString::localeAwareCompare`
  (no collation dependency in the workspace) — a reasonable approximation, not a true
  locale-aware comparison.
- **`pDst == pSrc` (moved by themselves vs by third parties) in the channel-move branch**: only changes the *text*
  of the original log, never the chosen `MsgType`/sound — omitted here without changing behavior (this
  STEP does not yet have a log/chat to populate, STEP 5).
- **No `qmIgnore`/`NotificationSoundBlocker` guard**: unlike the original (single-threaded,
  `pSelf == nullptr` during the initial burst as the only guard, reinforced by a counter for
  `UserJoin`/`OtherSelfMute` for the tail of the burst), `librumble`'s handshake already structurally separates the
  initial burst (returned once by `HandshakeOutcome`) from the live stream — the
  explicit `NetEvent::InitialSyncComplete` marker (see above) is enough on its own, no additional
  suppression counter needed.

## Test coverage

`cargo test --workspace` (in the devcontainer): 74 tests in the `rumble` binary (50 new in
`state::roster`, plus updates to `net::bridge`/`state::mod`), all passing; plus the
pre-existing tests from STEP 1-3. `librumble`: 65 tests (64 + 1 new for `PermissionDenied`), all
passing.

- **`state::roster::tests`** (50 tests): silent fold (partial deltas, incremental `links_add`/`links_remove`,
  "unknown user without name" guard), `visible_rows` (ordering, collapse,
  users-before-subchannels), and the entire sound decision table — new user
  (`ChannelJoinConnect`/`UserJoin`), channel move in all self/other/third-party combinations
  (including the "silent" case between two channels that are not mine), rename, `OtherSelfMute` (same-channel
  scope, never for myself, never from the echo of my own self-mute), listening add/remove
  (dedupe only on add), priority-speaker and mute/deaf/suppress (with the **two different mappings**
  self/other discovered by comparing against the original code — see below), the double sound for
  mute+explicit-undeafen in the same delta, linked channels (`links`), `UserRemove` (kick/ban/
  voluntary disconnect, unknown session, pre-sync).
- **`net::bridge::tests`** (5 tests, 3 new): replay of the initial burst, forwarding of
  live updates (`UserState`/`UserRemove`/`ChannelRemove`/`PermissionDenied`),
  `ConnectionCommand::MoveToChannel` translated into the correct `UserState` via `send_raw` (verified
  by reading the message actually written on the wire on the fake server side).
- **`sound::tests`**: all 24 `SoundEvent`s (including `PermissionDenied`) decode the embedded
  `.ogg` asset.
- **Not tested automatically**: `ui::roster` (real `gpui` rendering/clicks) — by construction
  (real widget/I/O, exempt from the `PLAN.md` convention); verified with a real run in the
  devcontainer instead (see below).

Real bug found and fixed while writing the tests: the self/other→sound mapping of
`priority_speaker` and that of mute/deaf/suppress **are not the same table** in the original —
`priority_speaker` distinguishes "I toggled mine" (`YouMuted`) from "someone else toggled mine"
(`YouMutedOther`), whereas mute/deaf/suppress collapses both cases into `YouMuted` as soon as the
target is me, regardless of who the actor was. The initial code mistakenly used
`priority_speaker`'s table for the other case too — discovered while writing
`suppress_on_myself_logs_even_with_a_channel_change` before implementing the function, not after.

`cargo clippy --workspace --all-targets -- -D warnings`: clean (two `if_same_then_else` and one
`clone_on_copy` fixed during drafting).

`cargo build --workspace`: binary linked. **Real run in the devcontainer against the real test
server** (credentials supplied at runtime, never in the repository; dedicated username
`rumble-step4-test`, never used to move channels/mute/deafen — standing constraint of the
project, see `librumble`'s `COMPAT_TESTING.md`): connection, handshake, initial roster sync
and rendering for 15s with no crash or panic (only expected ALSA warnings, no sound card in the
devcontainer — `SoundEngine::new()` fails non-fatally, consistent with STEP 2). Required
`VK_ICD_FILENAMES=.../lvp_icd.x86_64.json` for the Vulkan/AMD rough edge already documented in
`.devcontainer/README.md`.

## Open notes for the following STEPs

- **Import from `QSettings` etc.** (note inherited from STEP 3, still open — not touched here).
- **`Recording`, `Warning`/`Information`/`CriticalError`/`DebugInfo`**: no source event
  yet available in `rumble` to trigger them (see "Deviations").
- **Drag & drop to move a user between channels**: not implemented — only double click on a
  channel to enter it. `ui::roster`'s module doc explicitly records that nothing in the current design
  prevents adding it in the future (each row fully owns its own element tree),
  but it was not built in this STEP.
- **Channel ordering not locale-aware** (see "Deviations") — to be revisited if a true
  locale-dependent collation is ever needed.
- **`librumble` without pre-STEP-4 git history**: resolved with a single initial commit (see above);
  each subsequent `librumble` STEP can now go back to a normal commit-per-step.
