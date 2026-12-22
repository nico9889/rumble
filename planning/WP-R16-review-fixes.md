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

## Round 3: the two largest functions

| Task | Findings | Files |
| --- | --- | --- |
| 3A Connection | BR-25: `drive_connection` becomes a type with a method for each branch | `net/bridge.rs` and new modules under `net/` |
| 3B Events | BR-25: the event loop of `main` becomes a type of its own | `main.rs` and a new module |

Round 3 changes no behaviour. The limit of 1000 messages is the review's proposal; the message log is not saved, so older ones are gone.
