# WP-R16: corrections from the BeautifulRust review

**Status: accepted** (owner, 2026-12-22): all findings of `reviews/2026-12_beautifulrust_review.md` (BR-01 to BR-28), in several
rounds, divided among agents, before the Flatpak release. The owner leans towards Flatpak for the packaging, which is planned afterwards.

Each round starts from the merged result of the one before. Within a round the tasks do not share files, except for the few places
named below. After each round: one review of the whole diff, all tests, clippy, merge.

## Round 1: correctness, secrets, untrusted data

| Task | Findings | Files |
| --- | --- | --- |
| 1A Content and interface | BR-01, BR-02, BR-12, BR-18 (failed "Save image" is shown), BR-23 (`sanitize.rs`), BR-26, BR-27 | `chat/`, `state/avatar.rs`, `ui/image_actions.rs`, `ui/roster/finder.rs`, `ui/audio_wizard.rs`, `ui/assets.rs`, shortcut check in `main.rs` |
| 1B Network and audio | BR-03, BR-05, BR-08, BR-09, BR-10, BR-11, BR-14, BR-19, BR-20, BR-22, BR-23 (`dsp.rs`), BR-24 (`audio/`) | `net/bridge.rs`, `net/voice.rs`, `audio/`, start-up of the echo test in `main.rs` and its switch in `ui/settings.rs` |
| 1C Storage and settings | BR-04, BR-06, BR-07, BR-13, BR-18 (saving), BR-21, BR-23 and BR-24 (`identity/`) | `state/settings.rs`, `servers.rs`, `identity/`, `secret_store.rs`, `migration.rs`, `secure_fs.rs`, `ui/settings.rs`, `ui/server_list.rs` |

**Done** on 2026-12-22 (960 tests). Found on the way and corrected too: up to 20 ms of microphone sent while muted; a cut GIF that
made gpui's decoder loop forever; a held key that stayed on when a dialog opened; a password deleted when the Keychain could not be
read while its server was edited.

## Round 2: work that grows

| Task | Findings | Files |
| --- | --- | --- |
| 2A Chat | BR-15 (the last 1000 messages, a virtual list), BR-16, BR-28 (`ui/chat.rs`), BR-24 (`ui/chat.rs`) | `state/chat.rs`, `ui/chat.rs`, `chat/model.rs` |
| 2C Keychain | BR-18 (the rest): Keychain calls away from the interface thread | `secret_store.rs`, `servers.rs`, `identity/store.rs`, `ui/server_list.rs`, `ui/connecting.rs`, the two switches in `ui/settings.rs` |
| 2B Roster and settings page | BR-17, BR-28 and BR-24 (the rest) | `state/roster.rs`, `ui/roster.rs`, `ui/settings.rs`, comments elsewhere |

**Done** on 2026-12-22 (1009 tests). The chat keeps the last 1000 messages, 64 MiB of image files and 256 MiB of decoded images,
and draws only what is in view. In a test build a chat of 1000 messages is drawn in 6 ms instead of 340, a tree of 1000 channels in
25 instead of 320. All Keychain calls run one after the other away from the interface (`keychain.rs`). Tried on the official server
1.5.517 and with GNOME Keyring, stopped in the middle of a request: the windows go on, Cancel works, and what was asked is done once
it answers. Corrected after that: buttons outside the row of a server while connecting, and a text cut off in the edit dialog.

## Round 3: the two largest functions

| Task | Findings | Files |
| --- | --- | --- |
| 3A Connection | BR-25: `drive_connection` becomes a type with a method for each branch | `net/bridge.rs` and new modules under `net/` |
| 3B Events | BR-25: the event loop of `main` becomes a type of its own | `main.rs` and a new module |

**Done** on 2026-12-22 (1016 tests). `net/bridge.rs` is divided into the modules of `net/`, with `RunningConnection` in
`net/connection/`; the event loop is `EventLoop` in `event_loop.rs`, and `main.rs` went from 1895 to about 280 lines. Both were compared
branch by branch with the code they replace. The live check found an older defect, corrected too: at the first start the server list
covered the audio wizard. The whole work package is described in `STEP_9.29_review_fixes.md`.

Round 3 changes no behaviour. The limit of 1000 messages is the review's proposal; the message log is not saved, so older ones are gone.
