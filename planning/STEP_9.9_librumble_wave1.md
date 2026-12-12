# STEP 9.9 — librumble wave 1: pin move, L1 test, ping statistics, key wiping, announced senders, 64 decoders — ✅ done

Done on 2026-12-12 on work branch `wip/step-9.9` (worktree `/home/user/wip/step-9.9`, from
`claude/festive-fermat-82mikw` `039e87b`). Source: `WP-R03-librumble-review-alignment.md` part 1, rev. 2, accepted by
the owner on 2026-12-12: §1.1-§1.6, §1.9 tasks 1-5, the owner decisions of §1.11 (D-4 (C) 64, D-5 (C), D-7 (A)) and
§1.12. Certificate verification (§1.7, tasks 6-13) is STEP 9.10 and not part of this STEP; `sha2` and `subtle` stay.
No librumble change.


## Commits

| Commit | Item |
| --- | --- |
| `6389384` build(deps): move the mumble-client pin to librumble 27e057e (WP-L06) | §1.1, §1.3, task 1 |
| `5f5ec5f` fix(voice): build the ping statistics with librumble's PingStats conversion | §1.6 L11, task 2 |
| `06cad54` fix(net): wipe rumble's copies of the voice key with Zeroizing guards | §1.6 D-7, task 3 |
| `69f305c` fix(voice): play voice only from sessions the server announced | §1.4 D-5, task 4 |
| `7b1ce60` feat(voice): keep at most 64 Opus decoders per connection | §1.4 D-4 |
| `e4d225d` style(voice): rustfmt the STEP 9.9 code and shorten its bridge test | gate |

Each commit was checked with `cargo test -p rumble` (or the `net::` tests) on its own; the full gates ran on the last
one.


## 1. Pin move to `27e057e` — `crates/rumble/Cargo.toml`, `Cargo.lock`

- `mumble-client` `rev = "27e057e010adca3a7d57b58dcf231ca53e066175"` (librumble `main`, merge of PR #11, WP-L06), then
  `cargo update -p mumble-client`.
- **Lock diff, checked against §1.1, identical:** the three git packages (`mumble-client`, `mumble-crypto`,
  `mumble-proto`) move to the new rev; `mumble-client` gains the edge `aws-lc-rs`, `mumble-proto` the edge `zeroize`;
  `prost-build` re-selects `heck 0.5.0`/`itertools 0.13.0`, `prost-derive` `itertools 0.13.0`, `tempfile`
  `getrandom 0.4.3`. No package added or removed.
- **No compile breakage:** `cargo check -p rumble --all-targets` was clean at the new pin without a code change
  (rumble does not call `CryptOcb2::decrypt`, whose signature changed in PR #9), and the `net::` tests passed
  (98 with the L1 test).

## 2. L1 regression test (§1.3) — `net/voice.rs`

`a_legacy_tunnel_payload_of_nested_varint_markers_is_refused_without_crashing`: a `VoicePath` whose session is built
from a server `Version` 1.4.0 (asserted `WireFormat::Legacy`) receives, through `handle_incoming(.., Transport::Tunnel,
..)`, the payload `0x80` (legacy Opus header) followed by 100 000 bytes `0xF8`. Expected and observed:
`MalformedTunnelPacket`, no speaker stream, no talking change. The body runs on a thread spawned with a 2 MiB stack.

**Fail-before checked:** with `Cargo.toml` and `Cargo.lock` temporarily back at `c156822`, the same test aborts the
test process (`thread 'l1-regression' has overflowed its stack`, SIGABRT); at `27e057e` it passes (WP-L06 T2 refuses
the payload above 1024 bytes before parsing; T1 reads the markers in a loop). `IncomingOutcome` now derives `Debug`
for the assertion messages (no secret in it).

## 3. L11 — `ping_stats` through `PingStats::from` (§1.6) — `net/voice.rs`

`VoicePath::ping_stats` is `PingStats::from(self.session.crypt_state())`, librumble's shared conversion (T8). Same
fields as before; the values change in librumble: `late`/`lost` no longer wrap to `u32::MAX`, so other users'
"User information" dialogs no longer show 4 294 967 295 lost or late packets for a rumble user. No rumble test, as the
plan says (it would compare the function with itself; the rule is tested in librumble).

## 4. D-7 — `Zeroizing` guards for rumble's copies of the voice key (§1.6) — `net/bridge.rs`, `net/voice.rs`

- **Handshake copy:** `drive_connection` takes `outcome` as `mut` and moves the key material into
  `Zeroizing::new(outcome.crypt_setup.take())` inside the block that starts the voice path; the guard lends it to
  `VoicePath::start` and is dropped (the copy wiped) at the end of that block, on every path: started, failed
  (`VoiceUnavailable`), no voice at all (`voice_setup == None`). `VoicePath::start` now takes
  `crypt_setup: Option<&CryptSetup>` and `server_version: Option<&Version>` instead of `&HandshakeOutcome` (it read
  only those two fields); `VoiceStartError::NoCryptSetup` is unchanged.
- **`Message::CryptSetup` arm:** `let crypt_setup = Zeroizing::new(crypt_setup);` is the arm's first statement, so the
  copy is wiped also without a voice path and on the `break` when the reply fails to send.
- `Option<CryptSetup>` and `CryptSetup` implement `Zeroize` since `27e057e` (ADR-0058 D-10). The decrypt-IV reply is
  left alone (only this client's encrypt nonce, inside TLS). Residuals outside rumble's reach as listed in §1.6
  (handshake overwrite of a second `CryptSetup`, frame reader and rustls buffers). No test (freed memory is not
  observable), reviewed by reading.

## 5. D-5 (C) — voice only from announced sessions; jitter stream cap (§1.4) — `net/voice.rs`, `net/bridge.rs`, `audio/jitter.rs`

- **Known sessions:** `VoicePath::known_sessions: HashSet<u32>`. `drive_connection` fills it from the handshake's
  `user_states` (before their replay to the UI), `add_known_session` on every `Message::UserState` carrying a session,
  and `forget_sender` (the `UserRemove` arm) removes the session together with its jitter stream and decoder. The set
  is bounded by the roster. The own session is in the handshake's user states, so server loopback still plays.
- **Unknown sender:** `handle_incoming` decodes as before (librumble's decoder table is capped), but for an audio
  packet whose `sender_session` is not known it recycles the PCM buffer and returns the new
  `IncomingOutcome::UnknownSender { sender_session }`, logged at `debug` in `handle_voice_incoming`. No stream, no
  `TalkingChanged`, as upstream (`ServerHandler.cpp:315-322`).
- **Stream cap (defence in depth):** `JitterBuffer::set_max_speakers(NonZeroUsize)`; `VoicePath::start` sets it to
  `session.max_decoders()` (read from the session, so the two caps stay equal). A packet from a new speaker while the
  cap is reached first removes the stream heard least recently (a per-packet counter, not the arrival `Instant`, so
  packets within the same instant still have an order) through `remove_speaker`, which pushes `(session, false)`.
  A lowered cap removes the surplus at once. The map reserves `2 × cap + 2` entries, as librumble's table. Without a
  call (the jitter buffer's own unit tests) there is no cap.
- **Allocation:** the unknown-sender check is a `HashSet::contains`; nothing allocates per packet. The receive-path
  allocation test now runs its fixed set of three senders as announced sessions exactly at a cap of 3 (decoder table
  and jitter streams full): still 0 allocations per packet and per tick. Churn (a new sender replacing an evicted one)
  is not claimed allocation-free (a new `SpeakerStream` allocates its queue), as the plan says.

## 6. D-4 (C) — 64 decoders (§1.4, owner) — `net/voice.rs`

`const VOICE_MAX_DECODERS: NonZeroUsize = 64`, with a doc comment citing the owner decision (2026-12-12) and the churn
reasoning of §1.4 (a decoder is dropped only when a new sender arrives while 64 are held; alternating speakers never
rebuild one; upstream rebuilds its decoder on every talk spurt anyway). `VoicePath::start` calls
`session.set_max_decoders(VOICE_MAX_DECODERS)` on every new `VoiceSession`, before the jitter buffer's cap is read from
it. `forget_sender` on `UserRemove` stays (session ids are reused).

## 7. Tests and gates

`cargo test -p rumble`: 590 → **598**, all green. `cargo clippy -p rumble --all-targets -- -D warnings`: only the
pre-existing `enum_variant_names` on `chat/model.rs:87` (not touched). `cargo fmt --check` already fails on the base;
the lines this STEP added or changed are rustfmt-clean, and the three touched files have no more rustfmt differences
than before (`net/voice.rs` 111 → 109 hunks, `net/bridge.rs` 214 → 214, `audio/jitter.rs` 30 → 31 with identical
content: one pre-existing hunk split in two by a neighbouring reformatted line).

| Test | Where | Proves |
| --- | --- | --- |
| `a_legacy_tunnel_payload_of_nested_varint_markers_is_refused_without_crashing` (new) | `net/voice.rs` | L1: refused on a 1.4 session, 2 MiB stack; aborts at `c156822` |
| `voice_from_a_session_never_announced_is_not_played` (new) | `net/voice.rs` | `UnknownSender`, decoded (one decoder), no stream, no talking change |
| `an_announced_session_plays_until_the_server_removes_it` (new) | `net/voice.rs` | announced plays; after `forget_sender` `UnknownSender`; re-announced plays again |
| `announced_senders_beyond_the_decoder_cap_evict_the_least_recently_heard_stream` (new) | `net/voice.rs` | cap 3, 4 senders: 3 streams, 3 decoders, the least recently heard reported `false` |
| `a_started_voice_path_keeps_sixty_four_decoders_and_streams` (new) | `net/voice.rs` | D-4: `start` gives 64 decoders and a 64-stream cap |
| `drive_connection_plays_voice_only_from_announced_sessions` (new) | `net/bridge.rs` | end to end: handshake user, later `UserState`, never-announced sender, `UserRemove` |
| `a_new_speaker_at_the_cap_evicts_the_least_recently_heard_one` (new) | `audio/jitter.rs` | LRU by last packet, not by creation; `(evicted, false)` before `(new, true)` |
| `lowering_the_cap_evicts_the_surplus_at_once` (new) | `audio/jitter.rs` | no cap by default; lowering evicts; `2 × cap + 2` reserved |
| `the_receive_path_allocates_nothing_per_packet_or_tick` (changed) | `net/voice.rs` | announced senders at the cap: 0 allocations |
| `a_talk_spurt_allocates_only_at_its_edges`, `tunnelled_voice_is_decoded_without_decryption_and_never_requests_resync` (changed) | `net/voice.rs` | sender announced first |

The three D-5 tests in `net/` were checked against a mutation (the unknown-sender check disabled): all three fail.
The end-to-end test waits 200 ms of real time so the pump ticks drain the talking changes; it passed six runs in a
row.

## 8. Deviations and limitations

- **`VoicePath::start`'s signature** changed (crypt setup and version instead of `&HandshakeOutcome`), so the
  handshake's key can live in the guard; the plan only said that `start` "reads it from there". Internal to rumble.
- **`IncomingOutcome` derives `Debug`** (for test messages); it carries no secret.
- **Order of commits:** D-5 before D-4 as in the brief; until the D-4 commit the cap was librumble's 256.
- **A formatting commit** at the end instead of formatting inside each commit.
- **Not covered:** voice from a session announced only by a `UserState` that arrives *after* its first voice packet is
  dropped until the `UserState` arrives, as in upstream. Murmur sends the `UserState` first.

## 9. Needs a live check

- Voice from every user of a real server plays as before (handshake users, users who join later, a user who leaves
  and a new one who gets the same session id).
- Another user's "User information" dialog on rumble's user shows plausible lost/late counts (no 4 294 967 295).
- A 1.4 server still plays incoming voice.
