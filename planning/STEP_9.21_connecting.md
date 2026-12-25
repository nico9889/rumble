# STEP 9.21: Connecting (WP-R08)

Status: both builds done on 2026-12-22. Wave 5 of `WP-R04-parity-waves.md`.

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

## Second build

- **Access tokens** (D-3). "Access tokens…" in the Server menu, while connected. Saving sends them at once: a channel opens
  without connecting again. They are stored with the favorite where its password is (settings file or Keychain, and the
  Keychain switch moves both or neither), and used at every login. On a server that is not saved they last until the
  connection ends, or until "Add this server…" saves them too. `FavoritePassword` is now `SavedSecret`, with the same form in
  the settings file. Saved tokens that cannot be read do not stop the connection: the dialog says so.
- **Users and latency in the server list** (D-4, `net::server_watch`). While the list is open, each saved server is asked
  every 5 seconds through UDP, with a random number that the answer must repeat. The latency is the mean of the last 6
  answers. After 2 requests without an answer an icon says so. "Show users and latency" in the Network settings turns it
  off; it also stays off with Force TCP mode. A server that is not saved is never asked.
- **Server information** (D-6, `net::connection_report`). Server, voice and encryption, read again every 5 seconds only
  while the dialog is open. The bandwidth of the own voice is computed with upstream's formula.

## Checks of the second build

- 772 tests pass; clippy reports only the known `enum_variant_names`.
- Tried against the official server 1.5.517: a token opened a closed channel at once, opened it again after a restart of
  rumble, and closed it when removed; users and latency of a running server, the icon for one that does not answer; the
  three groups of the server information.
- A listener in place of a server counted the requests: one pair every 5 seconds with the list open, none after it closed,
  none with the setting off, and the switch works at once with the list open.
- Not checked: tokens in a real Keychain, the latency against that of the official client on a real network, Force TCP
  mode with the list open (only by a test).

## Found on the way

- rumble does not keep its bitrate under the server's bandwidth limit, and does not tell other users its ping. Both are in
  `MISSING_FEATURES.md`.

**Buttons moved (2026-12-26, owner).** "Reconnect now", "Cancel" and the seconds to the next attempt are in the sidebar, below "Connection lost", one above
the other; the title bar only says what is going on. "Cancel" of a first attempt is there too, and stays in the title bar only while the sidebar shows
the channels of another server.
