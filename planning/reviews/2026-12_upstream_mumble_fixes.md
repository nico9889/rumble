# Upstream Mumble fixes after the reference point: what applies to librumble / rumble

Read-only analysis, 2026-12-05. Nothing in either repository was edited.

## Ranges examined

| Upstream repo | From (exclusive) | To (inclusive) | Size |
|---|---|---|---|
| mumble-voip/mumble | `dedc8fbf5b433b7a1ffec5f9b4f57dbfd0a7e215` (2026-06-28, source of `proto/*.proto`, librumble `porting/STEP_1.md:43`) | `ca092bfa4b4cdeab9100f88ad6e7e5c86e9c6750` (2026-12-04, merge of PR #7541) | 440 commits, 116 first-parent entries (113 PR merges and 3 direct commits) |
| mumble-voip/libmumble | `4ce07284737cfc75ce2f1260ecd9ea3304055bd2` (2025-10-28, last commit before 2026-06-28; librumble's porting logs do not record a libmumble commit, so the fallback date was used) | `10a62f66e44b0b8df466b5d8390869b3f9c11d46` (2026-10-08, "Switch to ipxx") | 16 commits |

Our code was read at `/home/user/librumble` and `/home/user/rumble` (working tree as of today). Line numbers below are for that state.

Method: every merge that touches anything outside `src/murmur`, `src/database`, `src/tests`, translations or plugins was diffed (`git diff M^1 M`). Server merges were read at the commit-message level, plus the diff wherever the message described behaviour a client receives over the wire. Each candidate was then checked against our code.

---

## 1. APPLIES: we have the same bug

| # | Upstream | Upstream summary | Our affected code | Proposed fix | Repo | Size | Suggested test |
|---|---|---|---|---|---|---|---|
| A1 | PR #7134 (`33db0dd3`) "Fix audio dropout on RDP session start/end" | When an audio device was invalidated, removed or re-added (RDP session start/stop, USB unplug, default-device or format change), the WASAPI backend logged the error and stopped. Audio stayed dead until a manual restart. Also, the talking indicator stayed on when the mic disappeared mid-spurt. | `crates/rumble/src/audio/capture.rs:132` and `audio/playback.rs:41`: the cpal error callback only does `tracing::warn!`. Nothing reopens the stream. `AudioController` (`audio/mod.rs:215-290`) reopens only when the user changes the device in settings. `net/voice.rs:730-731,768-779` (`drain_capture`): in `TransmitMode::Voice` a tick with no captured frame keeps `was_talking` unchanged. If capture dies mid-spurt, the local talking indicator stays on and no terminator packet is ever sent. | (1) Replace the log-only error closures with ones that set a shared `Arc<AtomicBool>` "stream broken" flag (or `try_send` on a channel; it must not allocate in the callback). (2) In `AudioController`, poll that flag on a timer (about 1-2 s). When it is set, drop the stream and retry `open_input`/`open_output` on the saved device name, falling back to the default device as `device.rs:147` already does. Keep retrying while it fails. cpal 0.17 has no device-added notification, so polling stands in for upstream's "wanted device" registration. (3) In `VoicePath::drain_capture`, track the time since the last frame drained. If more than about 200 ms pass with `was_talking` set, end the spurt: send the padded terminator and set `was_talking = false`. That clears the indicator, as upstream now does. | rumble | M | Unit test for (3): call `drain_capture` with an empty ring for 250 ms after a talking frame. Assert that one terminator is emitted and `is_transmitting()` is false. Manual test for (1)/(2): unplug and replug a USB headset, or switch the PipeWire default sink, during a call. |
| A2 | PR #7402, commit `4e90a996` "Drop listener vol adj of disconnected users and removed channels". The commit message states: "Session IDs are recycled after a disconnect, and temporary channel IDs are reused once the channel is gone". Related: PR #7517 (client `UserModel::removeChannel` also drops channel listeners of the removed channel). | State keyed by session or channel id was not dropped when the user or channel went away. The next user or channel given the recycled id inherited it. | **Per-session state is not dropped on `UserRemove`:** `net/bridge.rs:802` (`locally_muted`) and `:806` (`local_volumes`) are only ever changed by `SetLocalMute`/`SetLocalVolume` (`:1182-1195`). The `UserRemove` arm (`:1000-1008`) only drops the jitter buffer. `ui/roster.rs:78` (`session_only_prefs`, used for users without a certificate) is cleared only by `reset()` (`:225`). `main.rs:637-650` does not touch it on `UserRemove`. A later user without a certificate who gets the same recycled session therefore starts locally muted or volume-adjusted, and its context menu shows the old prefs. `reapply_local_prefs` (`ui/roster.rs:178-183`) only overwrites this state for users with a cert hash. **Per-channel state is not dropped on `ChannelRemove`:** `state/roster.rs:194-203` removes the channel subtree, but `ui/roster.rs:58/82/85` (`collapsed`, `hidden_channels`, `pinned_channels`) and every user's `listening_channels` (`state/roster.rs:56,262-267`) keep the removed ids. A temporary channel created later with the reused id comes up hidden, pinned or collapsed, and is shown as "listening" for users who listened to the old one (`ui/roster.rs:413`). | (a) In `bridge.rs`'s `Message::UserRemove` arm, also `locally_muted.remove(&s)` and `local_volumes.remove(&s)`. (b) In `main.rs`'s `NetEvent::UserRemove` handler, call a new `RosterView::forget_session(session)` that does `session_only_prefs.remove(&session)` and clears `selected` if it points at that user. (c) Make `Roster::apply_channel_remove` return the removed subtree, or add a `forget_channels(&subtree)`. Strip those ids from every `User::listening_channels`, and on the view side from `collapsed`/`hidden_channels`/`pinned_channels`/`selected`. This also follows CLAUDE.md's "removing an entity ... must also handle the entities that pointed to it" rule. | rumble | S | `state::roster` test: listen to channel 5, remove 5, re-create 5, then assert that the user is not listening. `ui::roster` test, or a test on an extracted pure helper: put session 7 in `session_only_prefs`, apply `UserRemove{7}`, assert the entry is gone. Bridge test (pattern at `bridge.rs:1395`): `SetLocalMute{7,true}`, then `UserRemove{7}`, then voice from a new session 7 is mixed. |

Count: **2 APPLIES.**

### 1b. Related bugs found while checking candidates (no matching upstream fix in the range)

The upstream code was already correct in each case, so these are not "inherited" bugs. They turned up while comparing the code paths, and are listed here so they are not lost.

| # | Found while checking | Problem | Our code | Proposed fix | Repo | Size | Test |
|---|---|---|---|---|---|---|---|
| X1 | #7345 (IPv6/QoS UDP path; upstream binds `AnyIPv6` when the TCP peer is IPv6 and sends to the TCP peer's resolved address) | The UDP socket is always bound to `0.0.0.0` and then `connect()`s by re-resolving the hostname. For an IPv6-only server, an IPv6 literal, or a host whose first AAAA/A answer is IPv6, the `connect` fails. `VoicePath::start` then errors, `voice_path` is `None`, and the connection gets **no voice at all**: not even the receive-only tunnel, and incoming `CryptSetup` is ignored (`bridge.rs:1030-1032`). Re-resolving can also pick a different address than the TCP connection used. | `crates/rumble/src/net/voice.rs:540-541`; `net/bridge.rs:683` (`VoiceSetup{host: params.host}`); `:761-768` | Pass the TCP stream's `peer_addr()` into `VoiceSetup` (a `SocketAddr`, not host/port). Bind to `[::]:0` when it `is_ipv6()`, otherwise `0.0.0.0:0`, then `connect(peer_addr)`. | rumble | S | Test: start `VoicePath` against a `[::1]` UDP echo socket. Live check against an IPv6 murmur. |
| X2 | #7288 (IPv6 string handling) | `parse_mumble_url` splits host and port with `rsplit_once(':')`. `mumble://[::1]:64738` yields host `"[::1]"` with the brackets, which `TcpStream::connect` cannot resolve. `mumble://[::1]` returns `None`. | `crates/rumble/src/servers.rs:368-371` | Handle a leading `[` by taking up to `]` as the host, then an optional `:port`. Strip the brackets. | rumble | S | Unit tests for `[::1]`, `[::1]:1234`, `[2001:db8::1]:64738/chan`. |
| X3 | #7417 (server now drops connections that do not authenticate within 10 s) | The client has no connect, TLS or handshake timeout. A server that accepts TCP but never answers leaves the UI "connecting" forever. librumble deliberately leaves the timeout to the caller (`handshake.rs:8-10`), and rumble never adds one. | `crates/rumble/src/net/bridge.rs:601-675` | Wrap TCP connect, TLS and `Connection::from_stream` in `tokio::time::timeout` (for example 30 s total) and report `ServerDisconnected{reason:"timed out"}`. | rumble | S | A test with a listener that accepts and never writes; assert that the disconnect event arrives. |

### 1c. Optional client-side hardening (the upstream fix was server-only)

| # | Upstream | Note | Our code | Suggestion | Size |
|---|---|---|---|---|---|
| H1 | #7541 `1051f779` "Ignore certificate hashes sent by clients" (also `fa2cd6fe` for comment/texture hashes) | Servers without this fix forward a `hash` that a client sets in its own `UserState`. rumble keys persisted Local Mute/Ignore/Volume/Nickname on `cert_hash`, so on such servers a locally-muted user can escape the mute by announcing a fresh hash, or impersonate someone else's prefs. Upstream's client has the same exposure; the fix was made on the server. | `crates/rumble/src/state/roster.rs:253-255` (accepts `hash` in every delta); `ui/roster.rs:144-183` | The server only sets `hash` at authentication. Ignore a `hash` delta once a non-empty hash is known for that session, and log it. Comment and texture hashes: rumble never sends `RequestBlob`, so there is nothing to do. | S |

---

## 2. FEATURE items (new features, not fixes)

| Upstream | Feature | rumble status | In `MISSING_FEATURES.md`? |
|---|---|---|---|
| PR #6820 | "Allow not saving passwords": a choice in `FailedConnectionDialog`'s password prompt | rumble has no failed-connection or password re-prompt dialog at all. A `WrongServerPw` reject only prints "Wrong password." (`net/bridge.rs:712`). Favorites already allow a blank (unsaved) password (`servers.rs:201-211`). | **No.** The underlying "re-prompt for password/username on reject" dialog is missing too. |
| PR #6629 | Ctrl + mouse wheel over a user (tree and Talking UI) adjusts local volume | Per-user local volume exists as a context-menu slider (STEP 8.1, `ui/roster_actions.rs`). There is no wheel gesture. | **No** |
| PR #7302 (its basis) | "Force TCP mode" (the fix makes UDP pings respect it) | rumble has no Force TCP mode, and sending voice through the TCP tunnel is not implemented (`bridge.rs:1043-1047`). | **No** |
| PR #7345 (its basis) | QoS marking of voice packets (IP_TOS/IPV6_TCLASS 0xe0/0x80, Windows qWAVE) | Not implemented (no `set_tos`/DSCP anywhere). | **No** |
| PR #7210 | Image viewer with zoom and pan | **Already implemented** in rumble (PLAN.md STEP 5.8, `ui/image_viewer.rs`). | n/a |
| PR #7252 | Print the client version to the log on startup | Not logged at startup; the version only goes into `Version.release` (`bridge.rs:665`). Trivial. | No (trivial) |
| PR #7342 | Prefix connection log messages with the peer endpoint | Partly done: bridge warnings include `host:port`. | No (trivial) |
| PR #7473 | macOS: `NSLocalNetworkUsageDescription` in Info.plist (local-network permission) | rumble has no `.app` bundle or Info.plist yet. **Needed once rumble ships a macOS bundle**, together with `NSMicrophoneUsageDescription`. | No (packaging) |
| PR #7297 | Server honours the root channel's Enter ACL on connect | Server feature. The client handles the resulting `Reject{type: None, reason}` (see Section 3). | n/a |
| PR #7377 | Prefill the "Add favorite" dialog from the public-list search field | rumble has no public server list or search (`ui/server_list.rs:11`). | n/a |

---

## 3. ALREADY OK

| Upstream | Why our code is already correct |
|---|---|
| #7415 UDP encryption races, client side (`98c0f3b6`, `0e89bbbd`) | The crypt state has a single owner. `VoiceSession` owns `VoiceCryptState` (librumble `voice.rs:384`), and rumble's `drive_connection` is one `select!` loop on one task (`bridge.rs:972-1052`). UDP decrypt, tunnel decrypt, `CryptSetup` handling and encrypt all go through `&mut VoicePath`, so concurrent access cannot compile. There is no shared static buffer. The "request resync if no good packet for 5 s, at most every 5 s" policy is already `ResyncPolicy` (`net/voice.rs:383-420`). |
| #7405 check the TCP length before buffering the body | librumble's `FrameReader::try_decode` checks the size against `FrameLimit` as soon as the 6-byte header is buffered (`tcp.rs:343-349`) and reserves only after that check (`:393-395`). `read_frame` checks against `PROTOCOL_MAX_PAYLOAD_LEN` before reading (`tcp.rs:250-253`) and grows the buffer as bytes arrive. The length is a `u32`, so it cannot be negative. |
| libmumble `705481e` handle empty `CryptSetup` (zero-length body) | A zero-size frame decodes fine (`tcp.rs:351` with `size==0`). prost decodes an empty payload to the default message. `classify_crypt_setup` maps it to `UnexpectedShape`, and rumble replies with its encrypt IV (`bridge.rs:1030-1040`), matching `Messages.cpp`. Outgoing `CryptSetup` uses `Option` fields, so empty fields are never serialized (`voice.rs:198-210`). |
| #7323 always create CryptState on connect | `VoicePath::start` does not depend on QoS or audio devices. The only failure paths are a missing initial `CryptSetup`, Opus init, or socket errors (but see X1). |
| #7517 UserModel `removeAll`/`removeChannel` iterator invalidation | The iterate-while-mutating bug class cannot happen in Rust. `apply_channel_remove` collects the subtree first (`roster.rs:194-218`, iterative with a cycle guard), and `reset()` replaces the whole `Roster`. The semantic part of the upstream fix (listeners of the removed channel) is in A2. |
| #7401 / #7402 `7400fc68` / #7339 server channel-removal list iteration, temporary-channel id collision | Unpatched servers could send `ChannelRemove` while users were still inside. rumble then disconnects with "protocol violation" (`main.rs:577-595`), which is exactly what upstream's `msgChannelRemove` does. `apply_channel_state` is an upsert, so a `ChannelState` for an existing id (the collision case) is tolerated. |
| #7297 root Enter ACL produces `Reject{type None, reason}` | `describe_handshake_error` falls back to `reject.reason` for any type it does not special-case (`bridge.rs:701-718`). |
| #7371 remove the need for a successful ping or DNS before connecting | rumble never pings or pre-resolves favorites. Connect resolves directly (`bridge.rs:601`). |
| #7414 inverted hostname check in ConnectDialog | Regression of #7371 in a Qt dialog. rumble's Connect has no such check. |
| #7288 IPv6 `HostAddress::toString` | rumble and librumble do no hand-made IP formatting; Rust's `Ipv6Addr` `Display` follows RFC 5952. Related URL-parsing issue: X2. |
| #7419 PluginDataTransmission in the message-type table (docs) | librumble `tcp.rs:138-165` already has `PluginDataTransmission = 26`. |
| #7307 / #7356 / #7363 / #7529 connection refactors | Pure restructuring (CryptState out of Connection, a peerCertificate accessor, Net.h removal). librumble/rumble already keep TCP `Connection` and the UDP crypto (`VoiceSession`) separate. |
| libmumble `6a84847` (UDP assert), `10a62f6` (ipxx; BanList/UserStats now parse 4-byte addresses too) | Rust `recv` returns `usize`. librumble passes raw `bytes` for BanList/UserStats addresses, and rumble does not consume them yet (`bridge.rs:1059-1075`). When a ban list or user-stats UI is added, accept both 4- and 16-byte addresses. |
| libmumble `1ebb17a` Opus function renaming (packet frames vs samples) | Naming only, no behaviour change. |
| libmumble `19a2bcc`, `b57fa69`, `e3be13d`, `e2f67b7` | C++ copy/move semantics and a C++20 switch. Not applicable to Rust. |

---

## 4. N/A and skipped, grouped by reason (complete coverage of the 116 first-parent entries and 16 libmumble commits)

**Server-only, with no client-visible protocol change to handle** (the client mirror was checked and is listed above where one exists):
#7541 (other commits: self-only state checks, temporary access tokens, volume adjustments; see H1), #7521 name-pattern regex, #7504 password-auth (SuperUser hash, inapplicable password), #7505 Postgres, #7487 ICE meta->db, #7483 empty certificate, #7471 ACL groups, #7455 GCC warnings, #7438, #7420 logging, #7417 pre-auth timeout (see X3), #7402 (rest: rename via UserList, Ice registration, ACL groups, temporary groups, context-action removal, suppression broadcast, format specifiers, host map, temp-channel ids; the per-session part is A2), #7408 channel-property migration, #7386 regex anchoring, #7401 (see Section 3), #7339 hardening (rejected-connection state, plugin-data limits, deadlock), #7327 qdBasePath, #7313 password alphabet, #7309 TLS 1.3 ciphers, #7308 activity timer, #7329 Zeroconf, #7321 foreground/logging, #7355 systemd, #7254 reserved names, #7283 `HostAddress::match` netmask (ban matching), #7279 `CaseInsensitiveQString` (Qt helper with no Rust counterpart), #7315 DB `DataType` size parse.

**Platform or Qt-specific client code with no rumble counterpart:**
#7263 Windows `DisplayVersion` in OSInfo (rumble sends `OS`/`ARCH` from `std::env::consts`, `bridge.rs:666-667`), #7464 VersionCheck "arch" (no update checker), #7324 `QLibrary::unload` (dynamic audio backends), #7155 DBus domain (no DBus remote control), #5961 / #7466 / #7469 IPC socket/overlay pipe in `$XDG_RUNTIME_DIR` (no IPC or overlay), #7245 settings-backup prompt flag, #7244 preventWindowStates latch, #7241 `restoreState`/`restoreGeometry` workarounds, #7454 `Q_OS_MACOS` macro, #7302 UDP ping under Force TCP (no Force TCP mode; see FEATURE), #7377 (no public list).

**Positional-audio plugins and the plugin updater:** #7442, #7443, #7444, #7142, #7479, #7406.

**Translations:** #7452, #7410, #7400, #7361, #7344, #7289, #7268, #7250, #7203.

**CI, build, packaging and docs:** #7501, #7500, #7524, #7503, #7502, #7457, #7453, #7458 (macOS ad-hoc codesign; revisit when rumble ships a bundle), #7456, #7431, #7428, #7395, #7418, #7396, #7223, #7390, #7375, #7381, #7376, #7353, #7368, #7362, #7359, #7354, #7358, #7357, #7341, #7298, #7286, #6928, #7069, #7145, #7272, #7271, #7253, #7233 (OpenSSL 4 build fix in self-signed certificate generation; rumble generates its own), #7477; direct commits `bf162375` (CI, #7346) and `9ca3e17c` (README).

**libmumble build/CI:** `6b0a843`, `b5ff974`, `5924905`, `53829e9`, `69222ee`, `7ae92b0`, `3c5a4be`, `787bc84`.

---

## Counts

| Category | Count |
|---|---|
| APPLIES (inherited bug, port the fix) | 2 (A1 #7134, A2 #7402/`4e90a996` + #7517 semantics) |
| Related bugs found along the way (no upstream fix in range) | 3 (X1 UDP over IPv6, X2 IPv6 `mumble://` URLs, X3 no connect timeout) |
| Optional hardening (server-side fix upstream) | 1 (H1 #7541 cert hash) |
| FEATURE | 10 rows (none of them in MISSING_FEATURES.md; #7210 already implemented) |
| ALREADY OK | 15 rows (mumble 11, libmumble 4 groups) |
| N/A / skipped | the rest: about 30 server-only, 12 platform/Qt-only, 6 plugins, 9 translations, about 40 CI/build/docs, 8 libmumble build/CI |
