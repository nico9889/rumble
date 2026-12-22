# Rust review: the whole `rumble` client before packaging

Date: 2026-12-22. Code: `main` at `8b52794`, crate `crates/rumble`. Paths below are relative to `crates/rumble/src`.

`rumble` is a desktop Mumble client: a gpui interface, a dedicated Tokio thread for the network and voice, cpal/rodio for
audio. It is an application (no `lib.rs`, `publish = false`), edition 2021, Rust 1.100, so it is held to the simplicity
rules, not to the library API rules. The code is in good condition: threads, trust decisions and secrets are handled with
care, and no unsound `unsafe` was found. Five bugs should be fixed before anyone receives a package. **The most
important is BR-01: any user who may write a chat message or a comment can crash the client of everyone who receives it.**

Method: the `beautiful-rust` skills `rust-review`, `rust-best-practices` and `rust-port`, under the precedence set by
`CLAUDE.md`. Recorded decisions in `planning/` are not proposed again.

| Check | Result |
| --- | --- |
| `cargo test --locked -p rumble` (home and session bus redirected) | 907 passed, 0 failed, 40 s |
| `cargo clippy --all-targets -- -W clippy::pedantic` | no errors; pedantic warnings, used as leads, and the known `enum_variant_names` |
| `cargo fmt --check` | not run: the crate is knowingly not `cargo fmt`-formatted |

**Proven** means that a throwaway test, in a copy of the source since deleted, showed the behaviour. **Reasoned** means that it follows
from reading the code and its callers. The fixes of BR-01, BR-02 (GIF), BR-05 and BR-09 were tried in the same copy: they compile, the 907
existing tests still pass, and the tests that showed BR-02 and BR-05 no longer reproduce them. The other snippets are untested sketches.

Rule codes: `C-…` Rust API Guidelines, `M-…` Microsoft Pragmatic Rust Guidelines, "Item" Effective Rust, "Skill" the
`rust-review` and `rust-best-practices` skills, `CLAUDE.md` this repository.

## Must fix

### BR-01. A colour in a message crashes the client (`chat/sanitize.rs:514`)

**Rule:** no reachable panic on outside input (Item 18; `M-PANIC-ON-BUG`; Skill, "Correctness and soundness").
**Problem:** `parse_hex_color` checks the length in bytes and then slices the string at byte positions. A three- or
six-byte colour with a non-ASCII character is cut inside that character and panics, on the interface thread. The text
comes from the network: chat messages, comments, channel descriptions and the welcome text all pass through `sanitize`.
**Proven:** `<span style="color:#é1">` and `<span style="color:#a€bc">` both panic ("end byte index 1 is not a char boundary").
**Fix** (small):

```rust
fn parse_hex_color(hex: &str) -> Option<Rgb> {
    if !hex.is_ascii() {
        return None;
    }
```

Add both strings as regression tests.

### BR-02. A tiny animated image takes gigabytes of memory (`chat/sanitize.rs:416`, `state/avatar.rs:43`)

**Rule:** limit what untrusted input can make the program allocate (`CLAUDE.md`, untrusted remote peer; Skill, "Correctness").
**Problem:** `check_image` limits the encoded size (8 MiB) and each side (4096 px), but not the number of frames. gpui
decodes every frame of a GIF or animated WebP to a full canvas and keeps them all. This affects chat images, comments and
avatars, so one user can exhaust the memory of everybody who sees them. `Avatar::decoded_size` ignores the frames too,
so the avatar memory limit counts too little.
**Proven:** a GIF of 6,774 bytes, 2048 x 2048 with 100 frames, passes `check_image` and decodes to 1,677 MB (process peak 1.7 GB).
**Fix** (medium): give `check_image` a budget for all decoded frames, count lazily and stop at the limit. Do the
same for animated WebP, and pass the frame count to `decoded_size`. This is the part of the earlier finding M6 that a
remote user can trigger.

```rust
const MAX_DECODED_BYTES: usize = 128 * 1024 * 1024;
let per_frame = width as usize * height as usize * 4;
let allowed = MAX_DECODED_BYTES / per_frame.max(1);
let frames = GifDecoder::new(Cursor::new(bytes)).ok()?.into_frames();
if frames.take(allowed + 1).count() > allowed {
    return None; // or keep the first frame only
}
```

Counting decodes up to the budget once, so it is best done off the interface thread.

### BR-03. Push-to-mute is lost when the connection is made again (`net/bridge.rs:127`, `:158`; `net/voice.rs:790`)

**Rule:** state kept in two places must agree (Skill, "Make invalid states unrepresentable"); privacy.
**Problem:** `Carried::remember` keeps mute, deafen and the whisper key for the next connection, but not
`SetPushToMute`. The new `VoicePath` starts with `push_to_mute: false`, while `RosterView::reset_for_reconnection`
(`ui/roster.rs:742`) leaves its own flag set. If the connection drops while the key is held, the interface still says
muted, and in Continuous or voice activation mode the microphone is sent. Key repeat is ignored, so nothing corrects it.
**Proven in part:** `remember(&SetPushToMute(true))` changes nothing in `Carried`. The consequence is reasoned.
**Fix** (small), then apply it to the new `VoicePath` next to `self_mute`:

```rust
ConnectionCommand::SetPushToMute(held) => self.push_to_mute = *held,
```

### BR-04. The Keychain switch overwrites newer saved servers (`ui/settings.rs:105`, `:688-691`)

**Rule:** one owner for each piece of state (Skill, "Ownership"; a clone whose later changes are lost).
**Problem:** the Settings window copies the saved servers when it opens. "Use system Keychain" on the Servers page
migrates that copy and writes it back. A server added or edited in the server list while Settings is open is lost, and a
deleted one comes back.
**Proven:** with "a" saved, open the window, save "a" and "b", run the body of the switch: only "a" is left. The switch
body was copied into the test, not clicked.
**Fix** (small): drop the `favorites` field and read the current list when the switch is used.

```rust
let favorites = cx.global::<SettingsStore>().settings().favorites.clone();
let outcome = this.favorites_store.migrate_all(&favorites, enabled);
```

### BR-05. Very short speech is never played and the speaker stays "talking" (`audio/jitter.rs:412-419`)

**Rule:** correctness; the original client plays such speech (Skill `rust-port`: same observable behaviour).
**Problem:** a stream waits in `Buffering` until the target (40 ms by default, up to 200 ms after bad network periods)
is queued. If the speech ends before that, the end marker does not release it, and the timeout requires an empty queue.
The audio stays queued, the user is shown as talking, and the old fragment plays at the start of their next speech.
**Proven:** one 20 ms packet with its terminator, default settings, 10 s of rendering: nothing heard, no end reported, one
speaker left. The next speech, a minute later, starts with the old samples. The existing terminator test always reaches the target first.
**Fix** (small):

```rust
if !speaker.terminated && now.duration_since(speaker.last_arrival) > self.config.spurt_timeout
    && (speaker.queue.is_empty() || speaker.state == SpeakerState::Buffering)
{
    speaker.terminated = true;
}
// ...
SpeakerState::Buffering if !speaker.terminated && speaker.queued_samples + speaker.residual.len() < speaker.target_samples => {
```

## Should fix

### BR-06. A settings file that cannot be read is treated as missing and replaced (`state/settings.rs:631`)

**Rule:** do not lose the error (Skill, "Error handling").
**Problem:** `read_to_string(path).ok()?` turns a read error or invalid UTF-8 into "no file". The program starts with
defaults, and the next save replaces the file, without the `.bck` copy its own comment promises. Saved servers,
plaintext passwords and the active identity are lost.
**Proven:** a file with one invalid byte: defaults loaded, no backup, original gone after the next save.
**Fix** (small): only `NotFound` means missing. For the others, keep the existing backup policy:

```rust
let contents = match std::fs::read(path) {
    Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(), // or: back up, then None
    Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
    Err(e) => { back_up(path, &e); return None; }
};
```

### BR-07. Moving secrets deletes the old copy before the new one is safe (`servers.rs:464`, `identity/store.rs:262`, `:334`, `:409-460`)

**Rule:** fallible steps are checked before the irreversible one (Skill, "Error handling"; `M-LOG-STRUCTURED` does not replace a result).
**Problem:** all **reasoned**.

- Leaving the Keychain, `commit_staged` deletes the servers' Keychain entries, and only then does the caller save
  `settings.toml`. `SettingsStore::save` only logs a failure (`state/settings.rs:603`), so a full disk loses every password.
- `IdentityStore::save` writes the key to the Keychain first. If the `.cert` file then fails, the key is orphaned.
  `stage_migrate_to_keychain` has the same gap, also when reading the key back fails.
- In `stage_migrate_to_file`, an error in the read-back (the `?`, not the comparison) leaves a plaintext `.p12` behind.
- `commit_staged` ignores a failed `remove_file`, so the switch can report success with the plaintext `.p12` still there.
- `delete` removes the key before the file. If removing the file fails, an identity without its key stays listed.

**Fix** (medium): let `save` return its result; persist, then delete the old entries; clean up on every error path:

```rust
crate::secure_fs::write_private(&new_path, &cert_der).inspect_err(|_| {
    let _ = self.secrets.delete_secret(&id);
})?;
```

### BR-08. The end of a speech is often not announced to the others (`net/voice.rs:1045`)

**Rule:** a port keeps the observable behaviour (Skill `rust-port`); the method's own comment, "one terminator packet".
**Problem:** the terminator goes out only if samples are left over. When a speech ends on a packet boundary, nothing is
sent, and receivers wait for their timeout. In `rumble` this combines with BR-05: short speech without a terminator stays stuck.
**Proven:** three full 20 ms frames, then release: 0 packets, and none later. The existing test releases with 10 samples left.
**Fix** (small): send a silent terminator whenever at least one packet of this speech has gone out (`sent_in_spurt` is a new field, cleared at the end of the speech).

```rust
if !self.packet_acc.is_empty() || stalled || self.sent_in_spurt {
```

### BR-09. Echo cancellation receives the free space instead of the buffered audio (`net/bridge.rs:1808`)

**Rule:** correctness; the comment above it and STEP 6c say "fill level".
**Problem:** for an `rtrb::Producer`, `slots()` is the number of *free* slots. An almost empty 250 ms ring is reported as
almost 250 ms of delay, and the value moves the wrong way. `capture_fill_ms` does not divide by the capture channels,
so it is doubled in stereo. sonora's own estimator corrects this later, but starts from this value, so echo can be heard at the
start and after each reset.
**Proven** for the value (empty ring: 250 ms; 20 ms queued: 230 ms). The audible effect is reasoned, not measured.
**Fix** (small):

```rust
let queued = guard.playback.buffer().capacity() - guard.playback.slots();
```

### BR-10. The echo test's state does not reach new connections or a restart (`net/bridge.rs:1113`, `:1668`; `main.rs:637`)

**Rule:** state kept in two places must agree (Skill).
**Problem:** every connection starts with `loopback_active = false`. If the test is on when a connection starts or is made
again, both sides use the same microphone and speaker buffers and the voice goes to the server, although the test is meant to replace it. The
recorded trade-off covers only switching it while connected. Also, the switch is saved but never sent at start-up, so after a
restart Settings shows it on while it is off.
**Proven in part:** `SetLoopbackEnabled` changes nothing in `Carried`. The rest is reasoned.
**Fix** (small): add it to `Carried` as in BR-03, let `command_loop` stamp it on each new connection, and do not save `enabled`.

### BR-11. Turning on the echo test after a while floods the network thread (`net/bridge.rs:1118`)

**Rule:** a timer in a loop chooses its missed-tick behaviour (`M-YIELD-POINTS`).
**Problem:** the timer is created at start-up and polled only while the test is on. tokio's default is to
deliver every missed tick at once.
**Proven** on tokio's paused clock: 180,000 immediate ticks after one hour. They compete with the active connection on the same thread.
**Fix** (small); check the other `interval`s of the bridge too:

```rust
loopback_pump_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
```

### BR-12. Shortcuts fire while typing in the search field (`main.rs:371`, `ui/roster/finder.rs:29`)

**Rule:** the project's own rule UX-04: a key that types text does not fire a shortcut while writing.
**Problem:** only the message box is checked. With a letter or Space bound, searching for a user can mute, or open the microphone. Dialogs are not affected.
**Proven:** "Mute" bound to `h`, search field focused, "hello" typed: the text arrives and the user is muted.
**Fix** (small): `let composing = chat.compose_is_focused(..) || roster.finder_is_focused(..);`

### BR-13. Number fields change what is being typed (`ui/settings.rs:1789-1804`)

**Rule:** correctness.
**Problem:** the value is limited to the allowed range after each key, and the field is rewritten. Each step is also saved to disk and applied to the live connection.
**Proven:** typing 64000 into an empty 8000-512000 field gives 8000, then 80004, then 512000. Fields starting at 10 are affected too.
**Fix** (small): while typing, apply only values within range; limit and rewrite on Enter or when the field loses focus.

```rust
InputEvent::Change if (min..=max).contains(&typed) => subscription_set_value(typed, cx),
InputEvent::Blur | InputEvent::PressEnter { .. } => { /* clamp, set, rewrite */ }
```

### BR-14. A panic in the connection task goes unnoticed (`net/bridge.rs:1130-1142`)

**Rule:** a panic means stop, not carry on (`M-PANIC-IS-STOP`).
**Problem:** the task's `JoinHandle` is kept only to abort it. If the task panics, no event is sent: the interface stays
"connected" with no voice and no reconnection. **Reasoned.** A finished task also stays in `active`, so a later Disconnect
reports a second disconnection (known, L4).
**Fix** (small): a branch in the `select!` of `command_loop`:

```rust
ended = async { active.as_mut().unwrap().await }, if active.is_some() => {
    active = None;
    if ended.is_err_and(|e| e.is_panic()) {
        let cause = DisconnectCause::LocalProblem("The connection stopped because of an internal error.".into());
        let _ = events.send(NetEvent::ServerDisconnected { cause, retry_in: None }).await;
    }
}
```

### BR-15. The chat log grows without limit and is drawn in full (`state/chat.rs:73`, `ui/chat.rs:984`)

**Rule:** bounded growth for remote input (`CLAUDE.md`; `M-THROUGHPUT`).
**Problem:** the open part of M6. Every message is kept, with its images, and every render builds all of them. A busy
or hostile server makes the client slower and larger until it is restarted. STEP 5 left this "to be revisited". **Reasoned.**
**Fix** (medium): keep the last 1000 messages or so, and use gpui's `list`. The limit alone is small and worth doing first.

### BR-16. Each redraw of the chat copies every image (`ui/chat.rs:1789`, `:1238`)

**Rule:** no repeated copies in a hot path (`M-MEM-REUSE`, `M-HOTPATH`).
**Problem:** `gpui_image_source` copies and hashes all encoded bytes of every image (up to 8 MiB each) on every render,
including while the mouse moves during a selection. The accessible name of each message is rebuilt as well. STEP 5.6 flagged
this and postponed it because it needs a cache. **Reasoned.**
**Fix** (small): build the `Arc<gpui::Image>` once with the message, as avatars and attachments already do, and clone the `Arc`.

## Consider

- **BR-17. Work repeated on every render** (`state/roster.rs:896`, `ui/roster.rs:842`, `ui/settings.rs:575`, `:897`). The roster is
  cloned, and rows are found by scanning all channels and users for each channel (M7, open). Listing devices
  on each render of Settings is a recorded choice ("rarely opened page"). A new fact: the level meter on the Voice page
  marks the whole window as changed, so devices are listed and the backup file looked up about 50 times a second while that
  page is open. Reasoned; medium.
- **BR-18. Slow work on the interface thread** (`state/settings.rs:603`, `ui/image_actions.rs:38`). Saving settings (with
  `fsync`), Keychain calls and image files run there; Ctrl and the wheel save at every step. A failed "Save image" is only logged:
  show it. Known as M5 in part. Small to medium.
- **BR-19. No limit between network and interface** (`net/bridge.rs:716`). `events` is unbounded, so a server that sends faster
  than the interface reads fills memory. A bounded channel makes the connection wait. Reasoned; small.
- **BR-20. Stereo samples can swap sides** (`audio/capture.rs:139`). When the ring is full, the left sample can be dropped and the right one kept. Check `producer.slots() >= 2` first (L5, open). Small.
- **BR-21. Secrets leave their protected type** (`servers.rs:366`, `secret_store.rs`, password and token fields in `ui/`). `resolve_password` returns a plain
  `String` and `get_secret` a plain `Vec<u8>`, against the `zeroize` rule of `CLAUDE.md`. Return `Zeroizing`. The input widgets keep plain text regardless. Small.
- **BR-22. A refused permission can cancel another question** (`net/bridge.rs:2001-2008`). Any refusal for "ban" or "write" cancels the pending ban or rules request. Looks deliberate; the protocol gives no request number. Accept, or compare the channel.
- **BR-23. Tests that do not test their name** (`M-TAUTOLOGICAL-TESTS`). Small.
  - `identity/store.rs:641` looks up the secret "keychain-identity", but keys are named `identity-<time>`: the assertion always holds.
  - `chat/sanitize.rs:968` (`oversized_declared_dimensions_are_rejected`) only tries invalid base64.
  - `audio/dsp.rs:414` (`…does_not_stay_stuck_open`) prints a number and asserts nothing.
  - `identity/mumble_compat.rs:135` reads the real Documents folder of whoever runs the tests.
- **BR-24. Blanket `allow`** (`identity/mod.rs:19`, `sound/mod.rs:92`, `audio/dsp.rs:190`, `audio/mod.rs:282`, `ui/chat.rs:773`). The module-wide one says the module has no
  caller yet, which is no longer true, and hides dead code. Remove it; elsewhere use `#[expect(…, reason = "…")]` (`M-LINT-OVERRIDE-EXPECT`). Small.
- **BR-25. Very large functions** (`net/bridge.rs:1534`, 677 lines; `main.rs:560`, 455 lines). Each `select!` or event branch can become a
  method on a connection struct. BR-03 and BR-10 are typical of state spread over local variables. Known as D7/D8. Large, not before packaging.
- **BR-26. Interface text** (`ui/audio_wizard.rs:428`). "Set one in Settings > Shortcuts" breaks the `CLAUDE.md` rule on breadcrumbs. Suggested: "Set one in the Shortcuts settings before you connect." Its test at `:647` changes too. Small.
- **BR-27. Icons listed twice** (`ui/assets.rs`). An icon missing from one of the two lists shows nothing, and its comment says that nothing enforces the match. One table or one test does. Small.
- **BR-28. Comments that no longer match** (`M-NO-META-DESIGN-DOCUMENTATION`). Small, one pass:
  - `net/bridge.rs:1027` and `ui/chat.rs:1175`, `net/voice.rs:219`: the comment of one item sits on another;
  - `net/bridge.rs:316`, `main.rs:353`, `:762`: gpui 0.2.2, now 0.3.0;
  - `ui/chat.rs:598`: "no persisted settings system exists yet"; `ui/chat.rs:783`: all shortcuts suppressed, although function keys now work;
  - `state/settings.rs:623`: promises a backup that BR-06 shows missing;
  - `ui/roster_actions.rs`, `channel_url`: says the connected host is not available.

## Before packaging

1. Fix BR-01 to BR-05. BR-01 and BR-02 can be triggered by any other user, BR-03 sends audio the user believes is muted.
2. Fix BR-06, BR-07 and BR-04 before people store identities and passwords with a released version.
3. BR-08, BR-09, BR-11, BR-12 and BR-13 are small and visible to users: good candidates for the same round.

### What a sandbox (Flatpak) changes

From reading the code; nothing was run inside a sandbox. Findings that matter here: **BR-06**, **BR-07**, **BR-18**.

| Area | Where | What to do |
| --- | --- | --- |
| Settings, identities, pins | `config_file.rs`, `identity/store.rs`, `net/trust_store.rs` | The folders move to `~/.var/app/<id>`. An existing installation is not found: document it or offer an import. |
| Application id | `app_identity.rs`, `main.rs` | The Flatpak id, desktop file and icon names must equal the id in the code. |
| Keyring | `secret_store.rs` | Allow `org.freedesktop.secrets`. Without it the optional Keychain falls back to a file, only logged. |
| Notifications | `notify.rs`, through gpui and `notify-rust` | Allow `org.freedesktop.Notifications`. |
| Audio | `audio/device.rs`, cpal and rodio through ALSA | `--socket=pulseaudio` and an ALSA plugin for PulseAudio in the runtime. Test 48 kHz, device names and recovery after unplugging. |
| Official client's backup | `identity/mumble_compat.rs:28` | Reads Documents directly. Allow `xdg-documents:ro`, or rely on "Import from file". |
| Export identity | `secure_fs.rs` `write_private` | Writes a temporary file beside the target and renames it. Test through the document portal; if refused, write in place. |
| Dropped or pasted files | `ui/message_box.rs:601`, `ui/pick_image.rs:115` | Paths from outside may not be readable. Test, and check the error text. |
| Themes folder | `ui/settings.rs` `reveal_path` | Opens a folder under `~/.var/app`; check that it opens. |
| Certificates | `net/root_store.rs` | Uses the runtime's authorities, not the system's: a private authority makes the client ask. |
| Display, clipboard | gpui, arboard | Wayland and fallback X11. Test copying an image under Wayland. |
| Network | `net/` | `--share=network`. |
| Offline build | `Cargo.toml` | `librumble` and `sonora` are git dependencies: vendor them or generate the sources file. |
| Metadata | `packaging/`, `Cargo.toml` | Only macOS has a file. Missing: desktop file, AppStream metadata, icons, a version other than 0.1.0. No CI builds the package yet. |

## What's already good

- **Trust decisions.** An accepted certificate is stored only after the server proved it has the key, and only if the stored pin is still the one shown. A damaged pin file stops the connection instead of being ignored.
- **Real-time audio.** The device callbacks take no lock and allocate nothing, and tests with a counting allocator enforce this for the voice path.
- **Untrusted structure.** Channel trees are walked without recursion and with cycle checks, HTML nesting has a limit, and links have a list of allowed schemes and a confirmation.
- **Dialogs that act on a user** check the connection and the identity again first, so a reused session number cannot hit somebody else.

Also read and found sound: reconnection and its waiting times, ban and access-rule requests, the server list's queries, voice
targets and whisper separation, volume handling, redacted `Debug` types, atomic private files, the two-phase migration helper,
notification escaping, undo history limits, and roster menu permissions.

## Not covered

- All non-test code was read. **Test code was read only in part:** fully or nearly so for the sanitizer, jitter buffer, identity and trust stores, saved
  servers and private files; partly for voice, settings and `main.rs`. For the rest (chiefly `net/bridge.rs`, `state/roster.rs`, `ui/`) only
  names were read, plus searches for real paths, sleeps, the real keyring and missing assertions. All tests were run.
- No run with a real server, sound device, keyring, display or Flatpak. No Windows or macOS build.
- Dependencies and `librumble` were read only to check how `rumble` uses them.
- The plugin's online tools were not available; rules are cited from its local files.

## Lints

The project has no `[lints]` table. BeautifulRust offers `lints/lints.toml` and `lints/clippy.toml`. They would point at BR-24 (`allow` without
a reason), BR-25 (long functions, if that lint is on) and slicing as in BR-01 (`clippy::string_slice`, a restriction lint to enable by hand if the file does not). `CLAUDE.md` keeps
that configuration out of the gate, so this is the owner's decision. One more conflict, not a defect: the plugin treats a
poisoned lock as fatal, while `rumble` recovers it for the audio endpoints (`net/bridge.rs:1169`).
