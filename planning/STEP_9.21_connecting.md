# STEP 9.21: Connecting (WP-R08)

Status: first build done on 2026-12-22. The second build (access tokens, users and latency in the server list, server
information) is still to do. Wave 5 of `WP-R04-parity-waves.md`.

## Library

librumble moved to `0bd45db` (WP-L10: retry delays, refusals that waiting cannot fix, server ping, token update).
librumble-bot follows it since WP-B09.

## First build

- **Typed cause.** `NetEvent::ServerDisconnected` carries a `DisconnectCause`: by the user, removed (kick or ban), lost,
  unreachable, a problem on this computer, refused with its kind. A server that closes the connection properly, for example
  because it restarts, is now a lost connection; it used to look as if the user had disconnected.
- **Automatic reconnection** (`net::reconnect`). The network task makes a connection again if it was up and dropped, with
  librumble's delays (1 to 60 seconds, over again after 60 seconds connected). An attempt the user starts is never repeated.
  A kick, a ban, a certificate to accept or a refusal that waiting cannot fix ends it. "Name in use" is retried.
  - Mute, deafen, Force TCP and voice options go from one connection to the next, also when changed in between.
  - The user returns to the last channel if it still has the same id and name and may be entered.
  - Collapsed, hidden and pinned channels stay.
  - The title bar shows "Connection lost", the seconds to the next attempt, "Reconnect now" and "Cancel". Sound and log
    line come once.
  - "Reconnect automatically" in the Network settings, on by default. Off, it also ends a reconnection in progress.
- **Asking again** (`ui::connecting`). After a refused password, registered name, or name not valid or in use, a dialog asks
  for that only, in the window the user connected from. "Remember for this server" saves once the server has accepted.
  It is not offered for a server that is not saved.
- **Connecting without saving.** "Connect" in the new favorite's form, and "Add this server…" in the Server menu while
  connected to a server that is not saved.
- `ServerListWindow` no longer keeps its own copy of the favorites: they come from the settings, which the other dialogs
  change too.
- **Title bar.** The menu bar took the width that the connection status needed, so the reason of a disconnection was cut off
  with free space beside it.

## Checks of the first build

- 759 tests pass, the reconnection ones with a paused clock: which ends are final, the delays, at most 9 attempts in 120
  seconds against a server that hangs up at once, commands while waiting. Clippy reports only the known
  `enum_variant_names`.
- Tried against the official server 1.5.517: wrong password corrected and saved, name in use, connecting without saving
  and adding the server, server stopped and started again with the return to the last channel, "Reconnect now", "Cancel", a kick, and
  the same user connecting from elsewhere (the server removes the older connection, and rumble does not fight for it).
- Not checked: a network that really drops (Wi-Fi, suspend), Wayland, a password stored in the Keychain.
