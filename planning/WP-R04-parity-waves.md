# WP-R04: parity with the official client, in waves

**Status: Accepted** (owner, 2026-12-21): D-1 to D-5 as recommended. **Wave 1 implemented** as STEP 9.16
(`STEP_9.16_context_menus_by_permission.md`). Every later wave gets its own detailed plan and the owner's go before any
code.

**Sources.** `upstream:` is `mumble-voip/mumble` `master`, `src/mumble/`, read on 2026-12-21. rumble is `origin/main`
at `4633b87` plus documentation. `F..` findings are those of `reviews/2026-12_ui_ux_review.md`.

## 1. How this work runs

- **A few features at a time** (owner, 2026-12-21). One wave is one STEP: plan, go, code, a release build for the owner
  to try, then the next wave. The order can change between waves.
- **Every wave leaves the application complete.** No disabled entry announces a feature that does not exist yet: an
  entry appears in the wave that makes it work. This replaces the STEP 8.1 decision to show the whole Qt menu.
- **Rust quality is reviewed while writing.** `beautiful-rust:rust-best-practices` before the code and
  `beautiful-rust:rust-review` on each wave's diff. Older code is improved where a wave touches it, not in a separate
  refactoring.
- **The interface is reviewed on its own** in wave 2, then checked at the end of each wave against the rules that come
  out of it.
- **Shared behaviour goes to librumble first**, recorded there as a work package.

## 2. What is there today

Already at parity, or better: voice (UDP, TCP fallback, Force TCP), audio devices and processing, per-user volume, mute
and ignore, nicknames, private and channel messages, images, kick and simple ban, server mute (one way only, see 2.1),
priority speaker, channel listening, favourites, identities, certificate checks, Talking UI, in-window shortcuts.

librumble already encodes and decodes every message the missing features need (`Connection::send_raw`,
`mumble_client::Message`). rumble's bridge ignores the incoming ones (`net/bridge.rs:1577-1598`), so most of the work is in
rumble: bridge, state, interface.

### 2.1 Defects found while writing this plan

| # | Defect | Where | Wave |
| --- | --- | --- | --- |
| B1 | Server "Mute" and "Deafen" always send `true`. A user muted by an administrator cannot be unmuted from rumble, and the entry shows no check mark. Upstream toggles, and lifts `suppress` too (`MainWindow.cpp`, `on_qaUserMute_triggered`). | `ui/roster_actions.rs`, `user_menu` | 1 |
| B2 | Avatars of 128 bytes or more never appear: the server sends only `texture_hash`, and rumble does not ask for the image. That is nearly every real avatar. | `state/roster.rs`, `User::texture` | 3 |
| B4 | A channel hidden with "Hide" cannot be shown again before the next connection: its row, and so its menu, are gone. Upstream hides channels only while its channel filter is on. Found during wave 1. | `ui/roster.rs`, `hidden_channels` | 2 |
| B3 | "Hide" and "Pin" are offered on the root channel, where they make no sense (upstream: "hiding the root is nonsense"). | `channel_menu` | 1 |

## 3. The waves

| Wave | STEP | Content | librumble |
| --- | --- | --- | --- |
| 1 | 9.16 | **Context menus that fit the target**: permissions, no stubs, B1, B3 | shared `Permissions` type |
| 2 | 9.17 | **Interface review** of the whole application, then the fixes the owner picks | none |
| 3 | 9.18 | **Seeing people and channels**: large avatars (B2), comments, channel descriptions, User information, a mark on channels one may not enter | none |
| 4 | 9.19 | **Own profile and friends**: own comment and avatar, registering oneself, friends | none |
| 5 | 9.20 | **Connecting**: ask again after a wrong password or name, "do not save the password", access tokens, automatic reconnection, users and latency in the server list, "add this server", server information | to be checked (server ping) |
| 6 | 9.21 | **Listening and volume**: master output volume, push to mute, quieter others while someone talks, Ctrl and wheel on a user, listened channels in the tree with their volume | none |
| 7 | 9.22 | **Channels**: add, edit (name, description, position, maximum users, temporary), remove, link and unlink | none |
| 8 | 9.23 | **Moderation**: registering others, registered users, ban list, ban with address and duration, resetting comment and avatar | none |
| 9 | 9.24 | **Access rules**: channel password, groups and ACL editor | none |
| 10 | 9.25 | **Whisper and shout**, with their shortcuts | to be checked (voice targets) |
| 11 | 9.26 | **Finding and being notified**: search, channel filter, desktop notifications, what each event does (message, sound, notification), system tray where the platform allows it | none |
| 12 | after wave 6 | **Writing messages** (owner's request of 2026-12-21, see 3.1) | none |

Wave 12 was added after the others were numbered. It comes between waves 6 and 7, with the features for everyone.

**Why this order.** Wave 1 repairs what the owner sees every day and builds the permissions every administration entry
needs. Wave 2 comes before the new windows, so they are designed once. Waves 3 to 6 serve everyone who uses rumble;
7 to 9 serve administrators, who can use the official client meanwhile. Wave 10 needs its own design of targets.

### 3.1 Writing messages (wave 12)

The owner asked for a rich text editor, to send well-formatted messages, and for emoji suggestions while typing, like
`:heart` in other applications. The list may be aligned to the message box instead of the text cursor, if that is
simpler. Today the box takes Markdown and sends HTML (`chat/markdown.rs`), without any help or preview.

To settle in the wave's plan:
- **Kind of editor:** a formatting toolbar and shortcuts over the present Markdown, or an editor that shows the formatting
  while typing. The second depends on what the text components of `gpui-component` can do.
- **Same editor everywhere:** the main box, the private and channel message dialogs, and the comments of wave 4.
- **Emoji:** the source of the names (a new dependency needs the owner's yes), keyboard use (arrows, Enter or Tab, Escape)
  without taking Enter away from sending, and screen readers.
- **Known limit:** on Fedora 43 and later the emoji themselves are not drawn until gpui draws COLRv1 fonts
  (zed-industries/zed#66365, `STEP_5.6b_image_and_emoji_root_cause.md`). Suggestions would show names beside empty
  pictures there, so this part is worth more once that is solved.

**Not placed yet:** QoS marking, proxy, local-network discovery, public server list, `mumble://` links from the system,
recording, text-to-speech, global shortcuts, idle actions, interface languages, Talking UI appearance. They stay in
`MISSING_FEATURES.md` and PLAN.md, and are placed after wave 6. Packaging (STEP 10) is independent of the waves.

## 4. Wave 1 in detail: context menus that fit the target

### 4.1 Rules for a menu

1. An entry is present only if it can work on **this** target **now**: it exists in rumble, it makes sense for the target
   (oneself, another user, the root, the current channel) and the server lets the user do it.
2. No disabled entries (decision D-1).
3. A state is shown by a check mark on one entry ("Mute"), never by two entries ("Mute" and "Unmute").
4. Everyday entries come first, at the top level. Administration goes into one submenu, present only if it has entries.
5. Sentence case, `…` when the entry opens a window that asks for something, "for me" for what only changes this client.

### 4.2 The resulting menus

**Another user**

| Entry | Present when |
| --- | --- |
| Send message… | `TextMessage` or `Write` in their channel |
| Mute for me (check) | always |
| Ignore messages (check) | always |
| Volume… | always |
| Nickname… | always |
| *separator* | |
| Join their channel | another channel, and `Enter` or `Write` there |
| Move to my channel | another channel, and `Move` or `Write` (see 4.4) |
| *separator* | |
| Moderation, submenu | at least one of the entries below |
| – Mute on the server (check) | `MuteDeafen` or `Write` in their channel |
| – Deafen on the server (check) | `MuteDeafen` or `Write` in their channel |
| – Priority speaker (check) | `MuteDeafen` or `Write` in their channel |
| – Kick… | root `Kick`, `Ban` or `Write` |
| – Ban… | root `Ban` or `Write` |

**Oneself**: Mute, Deafen (the toolbar's own switches), Priority speaker when permitted.

**A channel**

| Entry | Present when |
| --- | --- |
| Join | not the current channel, and `Enter` or `Write` |
| Listen (check) | server 1.4 or later, and `Listen` or `Write`; always when already listening |
| Send message… | `TextMessage` or `Write` |
| Copy link | always |
| Pin (check), Hide (check) | not the root |

Removed until their wave: Local ignore TTS, View comment, Reset avatar, User information, Register, the three friend
entries, Add channel, ACL, Remove channel, Link, Unlink, Unlink all. The separate "Link" and "Unlink" of STEP 8.1 will
come back in wave 7 as one checked entry.

### 4.3 Permissions

- **Source.** `HandshakeOutcome::permissions` gives the root's. For the others the client sends `PermissionQuery` with a
  `channel_id` and the server answers with the bits; `flush` cancels everything known (`MumbleTCP.proto:484-495`).
- **When to ask** (upstream asks when a menu opens, `MainWindow.cpp:2646-2675`): the current channel after every move, and
  any other channel the first time its menu opens or its row is selected. One request per channel until a flush.
- **While the answer is missing** upstream assumes everything is allowed. rumble does the same for the everyday entries,
  but leaves Moderation out until the answer arrives; the open menu is then rebuilt (`PopupMenu::rebuild`). Showing
  "Kick" to someone who may not kick is the defect this wave removes.
- **The server decides.** Permissions only shape the menu; a refusal still arrives as `PermissionDenied`, shown in the log.
- **Types.** `Permissions` is a newtype over the wire bits, not `u32`. "Not known yet" is `Option::None`, not zero.

### 4.4 Structure of the code

- The choice of entries is a pure function, separate from `gpui`: `fn user_entries(&UserTarget, &Abilities) ->
  Vec<UserEntry>`, and the same for channels, with enums for the entries. The view only turns them into menu items. That is
  what the tests check.
- `UserMenuContext`'s flags (`is_self`, …) become an enum (`Oneself`, `Other { .. }`), and `open_reason_dialog`'s
  `ban: bool` a two-variant enum.
- The exact permission check for moving a user (source and target channel) is verified against upstream's server before
  the code.

### 4.5 Tasks

1. librumble (work package `WP-L08`, additive): the shared `Permissions` type with the documented bits (decision D-3).
2. Bridge: `PermissionQuery` in both directions, and the root permissions and server version in the connected event;
   `tokio::io::duplex` tests of the messages.
3. State: known permissions per channel; flush, channel removal and reconnection clear them; one pending request each.
4. Entry selection as pure functions, with a test for each row of 4.2.
5. The menus on top of it, with the submenu, the new labels and the rebuild on arrival.
6. B1: toggling, `suppress` included, with a test of the message sent. B3 follows from 4.
7. `beautiful-rust:rust-review` of the diff, the STEP log, `MISSING_FEATURES.md` updated, a release build.

**Checked by the owner on a real server:** the menus as an ordinary user and as an administrator, muting and unmuting
someone, moving a user.

## 5. Wave 2: the interface review

**Goal.** One look at the whole application as its users see it, not only at the code as in December's review. Its
result is a list the owner chooses from, then a STEP with the chosen fixes.

- **Material:** screenshots of every window and state from a running build, light and dark, at 100% and 200%, with a local
  test server full of channels and users. The owner's own complaints come first: please note them down while using the
  builds.
- **Checks:** the design line (`gpui-component`, Lucide), what is at the top level and what is hidden, density, wording and
  its consistency (F32, F33), menus of the menu bar (F19, F25), empty and error states, keyboard, contrast, and the
  findings of December still open or deferred.
- **Questions to settle for the later waves:** where details of a user or channel live (a window, a side panel, a card on
  hover); whether administration is one window or several; how settings are grouped as they grow.
- **Output:** `reviews/<date>_ui_review.md`, each finding with a picture, a reason and the options, and the UI rules it
  settles added to PLAN.md.

## 6. Decisions for the owner

**D-1. Entries the user has no permission for.**
1. **(recommended)** Leave them out. The menu shows only what works; administrators see more than others.
2. Show them disabled, like upstream. One learns that the function exists, but ordinary users see long menus again.
3. Leave them out, with a setting that shows everything disabled. One more setting to explain and test.

**D-2. Administration entries.**
1. **(recommended)** In one "Moderation" submenu, and "Manage channel" from wave 7. Everyday entries stay in sight, and
   Kick is not next to Join.
2. At the top level after a separator, like upstream. One click less for administrators, longer menus for them.

**D-3. Where the `Permissions` type lives.** librumble-bot already has one (`mumble-bot/src/ids.rs`).
1. **(recommended)** In librumble, taken from the bot's. rumble uses it now; the bot switches when the owner says so.
2. In rumble, a second copy. Nothing to coordinate, but two lists of the same bits.

**D-4. Order of the waves.**
1. **(recommended)** As in section 3: menus, interface review, then features for everyone, then administration.
2. Interface review first, then the menus. The menus would follow its rules from the start, but the current ones and
   the unmute defect stay longer.
3. Administration (7 to 9) before connecting and volume (5 and 6), if managing the server from rumble matters more.

**D-5. What is not ported at all**, besides plugins and the overlay, already excluded.
1. **(recommended)** Leave out: minimal view, the four window layouts and "lock layout", the "What's this?" help, the
   developer menu, anonymous statistics, and lowering the volume of other applications.
2. Leave out only what the owner names; the rest goes to `MISSING_FEATURES.md`.
