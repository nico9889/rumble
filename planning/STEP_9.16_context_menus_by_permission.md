# STEP 9.16: context menus that fit the target

Wave 1 of `WP-R04-parity-waves.md` (section 4), accepted by the owner on 2026-12-21. It replaces the STEP 8.1 decision to
show every entry of the Qt menus, disabled when it could not work.

## What changed

- **librumble** `015d069` (WP-L08): `mumble_client::permissions::Permissions`, taken from librumble-bot.
- **Permissions reach the interface.** The root's come with the handshake. The others are asked for with `PermissionQuery`
  when the local user enters a channel, selects a row or opens its menu, once per channel. `flush` drops them all.
  `state/permissions.rs` keeps them; `Roster::permissions_in` reads them.
- **The entries are chosen by pure functions** in `ui/roster_menu.rs`; `ui/roster_actions.rs` only builds the items. The
  tables of section 4.2 are its tests.
- **An open menu follows the permissions:** it is rebuilt when they change what it shows.
- **B1:** "Mute on the server" and "Deafen on the server" show their state and can be undone; a suppressed user can be let
  speak.
- **B3:** the root can no longer be hidden or pinned.

## Differences from the plan

- **SuperUser.** Upstream's server never answers a SuperUser's `PermissionQuery`, and refuses every action on them
  (`murmur/Messages.cpp`, `Server.cpp`). The plan did not know. Someone whose registration number is 0 has every permission
  without asking, and nobody sees moderation entries on them.
- **One's own menu** also has "Mute on the server" and "Deafen on the server" while the server silences the local user, to
  lift it, as upstream. They are at the top level: a submenu for up to three entries is not worth it.
- **"Move to my channel"** waits for the server's answer, like the moderation entries, and depends on `Move` in the user's
  channel. The server also checks the target channel; only it can tell.
- **No version check for "Listen".** A server older than 1.4 does not report that permission, which hides the entry, except
  for whoever has `Write`.
- **The menu reads the roster directly** instead of a `UserTarget` and an `Abilities` type: a test builds a small roster,
  and the row passes only an id.

## Checks

- 666 tests pass, 21 of them new: entry selection, permission storage, messages in both directions, unmuting. Clippy
  reports only the known `enum_variant_names`.
- Live, under Xvfb, against the official server 1.5.517 on this machine, with a second scripted user:
  - the four menus as an ordinary user and as the SuperUser;
  - muting, the check mark, and unmuting, as seen by the muted user;
  - "Moderation" appearing in an open menu when `Kick` and `MuteDeafen` were granted, and leaving when they were revoked;
  - the certificate prompt, its Accept button and the connection that follows.
- Not checked: Wayland, Windows, macOS; moving, kicking and banning on a real server; muting someone in a temporary channel,
  where the server wants `MuteDeafen` in the first permanent parent and its refusal shows in the log.

## Open

- B4 (hidden channels cannot be shown again) goes to the interface review.
