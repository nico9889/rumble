# Missing features for parity with the original client

A list of features present in the original Qt client that are not yet planned in any STEP of
`PLAN.md`, identified while executing a STEP and deferred by mutual agreement with the user
(see the rule in `PLAN.md` → "Conventions"). It is not a prioritized backlog: each item should be picked up
with a dedicated `/grill-me` session when it is decided to plan it into a proper STEP.

Since 2026-12-21 the order in which these are taken up is planned in `WP-R04-parity-waves.md`. An item leaves this list when
its wave is done.

## Identified during STEP 9 (grilling of 2026-07-30)

These emerged from comparing `GlobalShortcutType` (`mumble/src/mumble/GlobalShortcutTypes.h`) with the features
that STEP 9 makes bindable — these six have *no* underlying feature in `rumble` today, not just the
shortcut:

- **Global output volume control**: **done** in STEP 9.22, with its two shortcuts.
- **In-app search** (original: `ToggleSearch`, `Search::SearchDialog`): **done** in STEP 9.28, in the tree itself. Without upstream's
  regular expressions and case option. Upstream does not search messages either.
- **Hiding empty channels, and what each event does** (upstream's channel filter and "Messages" page): **done** in STEP 9.28, with
  desktop notifications. Left out: own sound files, a volume for each event, the window highlight.
- **Whisper/Shout**: **done** in STEP 9.27. Upstream's targets "Subchannel #1" to "#8" and its keys that change a held whisper are left out
  (`WP-R14-whisper-and-shout.md`, section 5).
- **Listen to Channel**: **done**, with its volume, in STEP 9.22. Its key, and one to join a channel, came with STEP 9.27.
- **Sending preset text messages** (original: `SendTextMessage`/`SendTextMessageClipboard`,
  text and target configured in advance, sent with a shortcut). Not implemented — today
  the only way to send a message in `rumble` is to compose it by hand in `ui::chat`.

## Identified during STEP 9, part B (implementation, 2026-07-30)

- **Always on top** for the main window (original: `LookConfig.ui`'s "Always on top mode").
  Not implementable with the current `gpui` 0.2.2: `WindowKind` offers no live-togglable option
  for a normal window (`PopUp`/`Floating` are set only once at window creation, and `Floating` is
  in any case relative to a *parent* window, which the main window does not have). At the platform level too, on Wayland (this project's primary development target) the
  `xdg-shell` protocol does not expose the concept of "always on top" at all for a normal
  top-level window — so it is not just a `gpui` gap, but a real platform constraint.
  To be reassessed if a different API or workaround emerges in the future.

## Identified during STEP 9, part B (grilling of 2026-07-30)

- **Talking UI appearance customization** (original: `LookConfig.ui`, "Talking UI" group —
  background color, substitution for abbreviated names, maximum channel name length, relative
  font size, "always keep users visible"). `rumble`'s Talking UI (STEP 7) already exists but has
  none of these customization options — a sub-project of its own, distinct from the generic "UI preferences"
  planned in STEP 9.

## Identified during the upstream fix triage (2026-12-05)

From the upstream Mumble history `dedc8fbf..ca092bfa` (`reviews/2026-12_upstream_mumble_fixes.md`, section 2).
The owner asked to record all of them; none is scheduled in a STEP yet.

- **Password re-prompt and "don't save password"** (upstream PR #6820, `FailedConnectionDialog`). **Done** in STEP 9.21:
  the dialog asks for what was refused and saves it only if wanted, once the server has accepted it.
- **The server's bandwidth limit** (found in STEP 9.21): **done** in STEP 9.22.
- **Lowering other applications while someone talks** (upstream's `bAttenuateOthers`). Not now (owner, 2026-12-22): it needs
  code for each system and, on Linux, a new dependency.
- **Ping times told to the server** (found in STEP 9.21). Upstream's TCP ping carries the mean and deviation of its UDP and
  TCP pings, which others see in the user information. librumble's `PingStats` has no such fields, so others see none for a
  rumble user. Needs a librumble work package first.
- **Ctrl + mouse wheel adjusts a user's local volume** (upstream PR #6629): **done** in STEP 9.22, in the roster. Not in the
  Talking UI.
- ~~**Force TCP mode**~~ (upstream setting, made consistent by PR #7302): **done in STEP 9.7**
  (`WP-R02-rumble-tunnel-and-udp.md` part 2, with librumble WP-L05): Settings › Network › Connection › "Force TCP
  mode" sends voice only through the TCP tunnel and stops UDP pings, applied at once; the automatic fallback, the
  return to UDP and the per-server "UDP did not work" memory follow the official client.
- **QoS marking of voice packets** (upstream, fixed in PR #7345): `IP_TOS`/`IPV6_TCLASS` (0xe0 for voice, 0x80
  otherwise) on the UDP socket, qWAVE on Windows. rumble sets no DSCP/TOS. Its setting would go on the Network
  settings page added in STEP 9.7.
- **Client version in the log at startup** (upstream PR #7252). Trivial.
- **Peer endpoint in connection log messages** (upstream PR #7342). Partly there: bridge warnings already carry
  `host:port`. Trivial.
- **macOS local-network and microphone permission** (upstream PR #7473). Needed once rumble ships a `.app`
  bundle (STEP 10): macOS 15+ blocks connections to local-network servers without
  `NSLocalNetworkUsageDescription`. Best-effort template in `packaging/macos/Info.plist` (untested, no macOS
  hardware); ad-hoc code signing of the bundle (upstream PR #7458) is also part of STEP 10.

## Owner's parity note (2026-12-06)

The owner noted that rumble is still far from parity with the original client, and that the original plan did not
list everything. Known gaps, beyond the sections above (several show as disabled entries in the roster context
menus, `ui/roster_actions.rs`):

- **Removing another user's comment or avatar** (administrators): **done** in STEP 9.25.
- **Channel administration**: adding, editing, moving and removing channels is **done** in STEP 9.24. The channel password and
  the **access rules and groups** ("ACL...") are **done** in STEP 9.26.
- **Channel links**: **done** in STEP 9.24.
- **Registering another user**, the **registered users** and the **ban list**: **done** in STEP 9.25.
- Other administrative features of the original not yet inventoried (e.g.
  server-side user moderation beyond what STEP 8.x covers): to be listed when a parity pass is planned.

**Out of scope:**

- **C++ plugins for in-game integration** (positional audio plugins and the plugin framework): excluded by design. Positional audio works with
  games that support Mumble Link (STEP 15).
- **In-game overlay**: excluded for its complexity, especially across platforms; a nice addition, not planned.

## Left out of recording (STEP 13, 2026-12-28)

- **FLAC, Ogg Vorbis and other formats** (upstream has them): not wanted, only more to maintain.
- **A keyboard shortcut** to start or stop, **a pattern for the file names**, **one file and separate ones at once**, **recording only some
  people**, **starting by itself**: not asked for.
