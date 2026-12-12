# STEP 9.12 — librumble wave 2: pin move to WP-L07, credentials builder, self-wiping CryptSetup, typed Reject, Channels — ✅ done

Done on 2026-12-12 on work branch `wip/step-9.12` (worktree `/home/user/wip/step-9.12`, from `origin/main` `225e522`).
Source: `WP-R03-librumble-review-alignment.md` part 2 (filled in by this STEP), librumble `porting/MIGRATION-L07.md`
§2.2 and `porting/WP-L07-rumble-migration.diff` at librumble `2f2587a` (merge of PR Mello-Bot/librumble#15, WP-L07).
Requested by the owner, relayed by the librumble review session. No librumble change.


## Commits

| Commit | Item |
| --- | --- |
| `4971fbe` refactor!: move the mumble-client pin to librumble 2f2587a (WP-L07) | WP-R03 §2.1, §2.2 (pin and migration; they compile only together) |
| `b4b421f` fix(net): keep the server password in a wiping buffer from the favourite to the handshake | §2.2 L3 |
| `57f6284` refactor(voice): classify UDP decode results with librumble's ResyncRule::observe_datagram | §2.2 |
| this commit, docs | records |

Each code commit was checked with `cargo test -p rumble` (the password commit with the `net::` tests); the full gates
ran on the last one.


## 1. Pin move to `2f2587a` — `crates/rumble/Cargo.toml`, `Cargo.lock`

- `mumble-client` `rev = "2f2587aa7d37a824a027ae3706d8d847b0e3c4c0"`.
- **Lock diff:** only the `source` lines of `mumble-client`, `mumble-crypto`, `mumble-proto` (3 lines). No package
  added or removed (979 before and after), no edge changed. `cargo update -p mumble-client` also re-selected
  `heck 0.4.1`/`itertools 0.11.0` (prost-build, prost-derive) and `getrandom 0.3.4` (tempfile) among versions already
  in the lock; the new rev does not need that, so the lock keeps today's selections (checked with
  `cargo metadata --locked`; every gate ran with `--locked`).
- The migration diff applied cleanly to `225e522`.

## 2. Migration — `net/bridge.rs`, `net/voice.rs`

- **Credentials:** `Credentials::new(params.username)`, `with_password` when the favourite has one.
- **Typed `Reject`:** `describe_handshake_error` matches `reject.kind` (`RejectKind`); same texts; the wildcard arm
  (the enum is non-exhaustive) keeps the server's reason, then "Connection rejected by the server.".
  `HandshakeError::LimitExceeded` and `MissingSession` take the existing non-`Reject` path (the library's text).
- **Non-exhaustive error enums:** every rumble match over a librumble error already had a wildcard that produces a
  text or an outcome; nothing to add, nothing swallowed.
- **`SecretCryptSetup`:** `VoicePath::start(.., Option<&SecretCryptSetup>, ..)` and
  `apply_crypt_setup_update(&SecretCryptSetup)`. STEP 9.9's `Zeroizing` guards are removed because the type wipes
  itself on drop. The handshake copy is still taken out of the outcome and dropped once the voice path is built, and
  the `Message::CryptSetup` value is dropped at the end of its arm, so the key lives exactly as long as before.
- **Codec:** `opus_channels(count)` maps the capture ring's count to `Channels` (2 → stereo, otherwise mono, as the
  old `channels as u8` after the clamp); `encoder.preset()` without `unwrap`.
- **Transport:** `on_udp_ping_sent()`; `VoicePath::send_udp_ping` loses the `now` parameter that only fed it.
- **Tests:** `HandshakeOutcome::default()` then assign (4 sites), `SecretCryptSetup::from(prost)` wherever a test builds a session or an outcome,
  `Channels::Mono`/`Stereo` at every `Encoder::new`, the bridge fake reads the decrypt-IV reply through the accessors, and the
  stream-error test sends `ServerSync { session: Some(1), .. }` and expects session 1.

## 3. Password in a wiping buffer — `net/bridge.rs`, `ui/server_list.rs`

`ConnectParams::password: Option<Zeroizing<String>>`. `connect_to` wraps the resolved password at once (a move, no
copy); `run_connection_with_deadline` hands it to `Credentials::with_password`, which keeps a `Zeroizing<String>`.
The clone carried as retry data by `NetEvent::CertificateUntrusted` is wiped too. `Debug` stays hand-written and
redacted. `FavoritesStore::resolve_password` still returns a plain `String` (the copy read from the file or Keychain;
out of scope here).

## 4. `ResyncRule::observe_datagram` — `net/voice.rs`

`handle_incoming` asks librumble's shared rule for UDP results instead of classifying by hand; the tunnel never
counts. Same values: decrypted (decoded or not) good, `Decrypt(Rejected)` a failure, `TooShort`/`TooLong` (and any
future `Decrypt` error) neither. Mutant (the UDP arm returning `false` without calling the rule): 
`udp_decrypt_failures_ask_for_resync_only_after_five_quiet_seconds` fails.

## 5. Tests and gates

`cargo test -p rumble`: 639 → **640**, all green. `cargo clippy -p rumble --all-targets -- -D warnings`: only the
pre-existing `enum_variant_names` on `chat/model.rs:87`. `cargo fmt --check` already fails on the base; the lines this
STEP touched were run through rustfmt, and the touched files have fewer rustfmt differences than before
(`net/voice.rs` 109 → 105 hunks, `net/bridge.rs` 205 → 204, `ui/server_list.rs` 36 → 36).

| Test | Where | Proves |
| --- | --- | --- |
| `typed_rejects_and_the_new_handshake_failures_are_described` (new) | `net/bridge.rs` | a library-built `Reject` maps like a wire one; `MissingSession`/`LimitExceeded` show the library's text |
| `drive_connection_reports_disconnect_with_a_reason_on_stream_error` (changed) | `net/bridge.rs` | still reaches the disconnect with a `ServerSync` that carries a session |
| the existing reject, voice and transport tests (migrated) | `net/` | same behaviour on the new API |

## 6. Deviations and limitations

- From the migration diff: the password type, the guards removed, `now` dropped instead of `_now`, `opus_channels`,
  `observe_datagram`, the new test (WP-R03 §2.5).
- Tests still build `Reject` from the prost message (`Reject::from`) rather than `Reject::new` as MIGRATION-L07
  suggests, so they keep covering the wire value to text path; the new test covers `Reject::new`.
- **F-R1-10g** (refuse-all verifier) is still open in librumble at `2f2587a`: `client_cert_tls::no_roots_sentinel`
  stays. F-R1-4c (second handshake `CryptSetup`) is closed in librumble and comes with the pin; nothing in rumble
  worked around it.

## 7. Needs a live check

- Connecting to a real Murmur with and without a server password, and a wrong password ("Wrong password." in the
  chat log).
- Voice in both directions over UDP and over the TCP tunnel, a preset switch in Settings during a call, and a server
  restart or network change that makes the server resend a `CryptSetup` (resync).
- A 1.4 server still connects (chat, roster, incoming voice).
- A large public server still connects (the handshake limits are far above any real server).
