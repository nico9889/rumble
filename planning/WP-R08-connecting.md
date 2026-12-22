# WP-R08: connecting (wave 5, STEP 9.21)

**Status: accepted** (2026-12-22, section 6). Two builds, both done (`STEP_9.21_connecting.md`).

Wave 5 of `WP-R04-parity-waves.md`: asking again after a refused name or password, access tokens, automatic reconnection,
users and latency in the server list, "add this server", server information.

**Sources.** Upstream `master` read on 2026-12-22: `mumble/MainWindow.cpp`, `mumble/Messages.cpp`,
`mumble/widgets/FailedConnectionDialog.cpp`, `mumble/Tokens.cpp`, `mumble/ServerInformation.cpp`,
`mumble/ConnectDialog.cpp`, `MumbleProtocol.cpp`, `murmur/Messages.cpp`, `murmur/Server.cpp`, `murmur/Meta.cpp`. The ping of
section 1 was also tried against the official server 1.5.517.

## 1. What the server does

- **Refusals have a type.** Name not valid, name in use, wrong password or certificate of a registered user, wrong server
  password, server full, certificate required and others. rumble turns them into text at once, so the interface
  cannot tell them apart today.
- **"Name in use" may be about oneself.** After the network drops, the server can keep the dead connection for a while. It lets
  the same person in again only from the same address or with the same certificate.
- **It bans whoever connects too often.** By default, more than 10 connections from one address in 120 seconds, successful
  ones included, mean a ban of 300 seconds. Upstream retries every 10 seconds, so a server that answers and refuses each
  time, for example because it is full, can end in that ban.
- **Access tokens** are words that open the channels whose rules name them. They are sent with the login. A second
  `Authenticate` with only tokens replaces them while connected, and the server then says again which channels may be entered.
- **Users and latency** come from a UDP request without a login. The answer carries version, users, maximum users and
  bandwidth per user. There are two forms: servers before 1.5 know only the old one, and 1.5.517 answered both. An
  administrator can turn the answer off (`allowping`), so silence does not mean that the server is down.

## 2. What the user sees

- **Asking again.** After a refused name or password, a dialog says what was refused and asks for that only. It has "Connect"
  and "Cancel".
  - Wrong server password: the password.
  - Wrong password or certificate of a registered name: name and password, and the identity that was presented, which can be
    changed there. Often it is the identity that is wrong, not the password.
  - Name not valid or in use: the name.
  - A check box **"Remember for this server"** saves the changes to the favorite, and only once the server has accepted them.
    Upstream saves before trying.
- **Automatic reconnection.** When a connection drops, the place that shows the connection status says "Connection lost" and
  when the next attempt is, with "Reconnect now" and "Cancel". The disconnection sound plays once. After reconnecting:
  - one is back in the last channel, as upstream, if it still exists and may be entered;
  - mute and deafen are sent again, as today;
  - collapsed, hidden and pinned channels stay as they were. Today every connection resets them.
- **When it does not reconnect:** after "Disconnect", a kick, a ban, a refused password, name or certificate, or a server
  certificate that must be accepted.
- **"Access tokens…"** in the Server menu, enabled while connected, opens a list where tokens are added, changed and
  removed. "Save" applies them at once: the marks on closed channels change without reconnecting.
- **Server list.** Each favorite shows users ("3 of 10") with an icon and latency ("24 ms"). A server that does not answer shows
  nothing there, with the explanation in a tooltip.
- **"Server information…"** in the Server menu: address, users and maximum, version and system of the server, bandwidth
  used and allowed, voice transport, UDP and TCP latency, packets late and lost, encryption, server certificate.
- **"Add this server…"** in the Server menu: see D-5. rumble can connect only to favorites today, so alone this
  entry would never be enabled.

## 3. How it is built

**In librumble first, as WP-L10.** Everything is additive.
- **`server_ping`**: writes the request in both forms and reads the answer. It opens no socket, as the rest of the
  library. Input is untrusted: exact sizes, no panic, tests with truncated and foreign packets.
- **Retry delays**: the bot's `Backoff` (1 second, doubling up to 60, partly random) and its rule for refusals that waiting
  cannot fix (`RejectKind::is_configuration`) move down, because rumble needs both. librumble-bot then uses the library's,
  in the same piece of work, with no change of behaviour. The main near session is told.
- **Token update**: the `Authenticate` with only tokens.

**In rumble.**
- `NetEvent::ServerDisconnected` carries a typed cause instead of an optional text: asked by the user, removed by the
  server, lost, refused with its kind. The interface decides on the type and never on the text.
- **The network task does the retrying**, because it already owns the `ConnectParams`: the password stays in its wiping
  buffer and does not travel through the interface more than today. "Disconnect" and a new connection stop it.
- **Pace.** The delays above give at most 9 attempts in any 120 seconds, below the server's threshold. "Reconnect now"
  counts like any attempt and does not start the delays over. They start over after 60 seconds connected.
- **"Name in use" during a reconnection** is retried, since it may be the dead connection. On a connection the user started, it
  asks for another name.
- **Pinging** runs only while the server list is open: every 5 seconds for each favorite, average of the last answers. The
  timestamp is masked with a random number and the sender's address is checked, so that nobody else can fake an answer.
  With "Force TCP mode" on, or with the setting of D-4 off, nothing is sent.
- **Tokens are secrets**: wiping buffers, redacted `Debug`, stored as D-3 says.
- **Latency and encryption** are known to the network task (`VoicePath::ping_stats`, rustls). It hands them over every 5
  seconds only while the information dialog is open.

No new dependency.

## 4. Tasks

**First build**
1. librumble WP-L10, librumble-bot aligned, near told, pin moved here.
2. Typed cause of a disconnection; connection status with "waiting to reconnect".
3. Reconnection in the network task: delays, stops, last channel, view kept. Tests with the paused clock.
4. The dialog that asks again; saving after acceptance.
5. D-5, if accepted.

**Second build**

6. Access tokens: storage, dialog, sending at login and while connected.
7. Users and latency in the server list.
8. Server information.

Each build: `beautiful-rust:rust-review` of the diff, a live check against the official server (wrong password, name in use,
server restarted, kick, a channel opened by a token), STEP log, release build.

**Checked by the owner on a real server:** a network that really drops (Wi-Fi off and on, suspend), latency against that of
the official client.

## 5. Not included

- **Public server list, local network discovery, `mumble://` links opened from the system, proxy.** Not placed in a wave yet.
- **Connecting at startup** to the last server, which upstream has and leaves off.
- **Passwords of channels**: wave 9. They are built on tokens, so this wave prepares them.
- **The server's Registered users and Ban list**: wave 8, done in STEP 9.25.

## 6. Decisions of the owner

**Answers (2026-12-22):**
- **D-1, D-2, D-3, D-5, D-6, D-7:** the first.
- **D-4:** the second, a setting to turn it off, so that one's public address is not shown. It is only ever about saved
  servers: if a public list comes one day, its servers are not asked without a decision of their own. Checked in upstream
  afterwards: its consent question and its network setting are about the public list, while favorites are always asked.

The options as they were proposed:

**D-1. When rumble reconnects by itself.**
1. **(recommended)** Only after a connection that was up. A first attempt that fails says why and stops there: often the
   address is wrong, and trying again does not help.
2. Also when the first attempt fails, as upstream. Useful for a server that is still starting, but a mistyped address is
   tried until one presses "Cancel".

In both cases it is on by default, as upstream, and can be turned off in the Network settings.

**D-2. "Remember for this server" in the dialog that asks again.**
1. **(recommended)** It starts as the favorite is: checked if a password was saved, unchecked if it was left empty. Whoever
   chose not to save it does not have to say so again.
2. Always checked, as upstream. Fewer steps for most people, but it saves a password that was left out on purpose if one does
   not notice.
3. Always unchecked. Nothing is saved by accident, but a changed password must be confirmed by hand.

**D-3. Where access tokens are kept.**
1. **(recommended)** With the favorite, in the same place as its password: the settings file, or the system Keychain if
   it is on for servers. One rule for all the secrets of a server.
2. Only in the Keychain. Safer, but tokens cannot be saved where the Keychain is off or missing.
3. Only in memory. Nothing on disk, but they must be typed at every start.

**D-4. Asking servers for users and latency.** Each request shows one's address to the server, also without connecting.
1. **(recommended)** Always, while the server list is open, as upstream does for favorites. They are servers one chose.
2. The same, with a setting to turn it off. More control, one more setting to explain.

**D-5. "Add this server".** Today every connection starts from a favorite.
1. **(recommended)** Add a way to connect without saving: the form of a new favorite also gets a "Connect" button. "Add
   this server…" then saves the server one is connected to. Good for trying a server once.
2. Leave the entry for when the public list or `mumble://` links exist. Less work now, and a server still must be
   saved to be tried.

**D-6. Where the server information is shown.**
1. **(recommended)** In a dialog opened from the Server menu, as upstream. It is looked at now and then, and does not take
   the place of the user or channel one is reading about.
2. In the details panel, when the root channel is selected. The chat stays usable, but the panel must hold the root's
   description and the server's data together.

**D-7. How many builds.**
1. **(recommended)** Two, as in section 4: first what concerns lost and refused connections, then tokens, latency and
   information. The first can be tried sooner.
2. One with everything. A single round of testing, later and longer.
