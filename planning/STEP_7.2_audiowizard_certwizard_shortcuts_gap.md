# STEP 7.2 — Closing the AudioWizard/CertWizard/Shortcuts gap

Opened by an explicit `/grill-me` session following STEP 7.1: the user compared STEP 7.1 point
by point with the original Mumble client and reported 11 real deviations/omissions, asking for
a systematic check against the original source before proceeding. The 11 items, after verification (two
background research agents on `mumble/src/mumble/AudioWizard.*`, `Cert.cpp`, `GlobalShortcut*.cpp`, all
confirmed real with file:line citations) were all confirmed and, after two rounds of triage with
the user, **all** kept in scope for this step (none deferred) — see the session history for the two cross-cutting decisions explicitly asked of the user: no JACK dependency
(superseded by PipeWire, already reached transparently through `cpal`'s ALSA host) and a wizard dedicated to
separate screens (not a reopening of the Settings window).

## How it was carried out

At the user's explicit request ("delegate one agent per feature... have them work sequentially,
they must not step on each other's toes"), the whole job was orchestrated as a sequential `Workflow`
of 11 stages — one agent per feature, each reading PLAN.md and the real code produced
by the earlier stages (not just its own brief), verifying build/test/clippy inside the devcontainer
before finishing, and committing its own slice. The first time in this project that `Workflow` is used for
multi-agent implementation work (not just research).

**A real failure handled live**: stage 8 (VU-meter/VAD, the most technically new — no cross-thread
plumbing of live state existed before) died mid-response from a transient API connection error. The
workflow script did not check the return value of each `agent()` — a dead agent returns `null`, it does not
raise an exception — so the pipeline silently continued with the following stages (9, 10, 11) instead of
stopping. Diagnosed by reading `journal.jsonl` (not assumed from the user's error message alone): 10 of the 11 stages completed and
committed, the 8th skipped without leaving a trace. Fixed by relaunching stage 8 as a standalone `Agent`
against the already-complete code of the other 10 (not a `resumeFromRunId`, since the original pipeline
was neither paused nor killed, but still "running" in the sense that it had already moved on
past the failure) — the recovery agent was able to reuse/extend what had already been built by
`audio::loopback` (which had left an explicit note "VU-meter not yet present") and by
`ui::audio_wizard` (same note).

## What was done (full detail in PLAN.md, STEP 7.2 section)

Eleven pieces, in dependency order:
1. Conversion of every remaining Italian UI string (STEP 7, 7.1, 5.2) to English — a hygiene pass
   before each subsequent agent wrote new UI in English from the start.
2. Optional name/email on identity generation (mirror of `CertWizard`, CN + SAN email via `rcgen`).
3. Certificate import from an arbitrary file (native file picker, not just the auto-detected backup).
4. Real key-capture widget for push-to-talk (`ui::keystroke_capture`, replaces the free
   text field of STEP 7.1 — key+modifiers, Escape cancels).
5. Dedicated "Shortcuts" page (moves the PTT capture there, mirroring the original's structure).
6. Configurable receive jitter buffer margin.
7. Voice quality/latency presets (Low/Balanced/Ultra/Custom + "Allow low delay mode") — variable
   Opus packetization (10-60ms) on the send side, **not applicable hot** (a real limit of `librumble`,
   `VoiceSession` does not expose its own `Encoder` — declared deviation, not a bug).
8. Live VU-meter/VAD (recovered after the connection failure, see above).
9. Cross-platform audio backend selection (`cpal` host), no JACK.
10. Local loopback test ("echo test") with simulated packet loss/delay, independent of the
    connection, reuses `audio::jitter::JitterBuffer` for reordering instead of reimplementing it.
11. Audio setup wizard forced at first launch (`ui::audio_wizard`, four screens: Welcome,
    Devices, Test, Done — reuses the device-selection/loopback/VU-meter components already built above).

## Test coverage

315 tests in total (up from 244 at the start of this step) — independently verified by this session
(not just from the agents' self-report): `cargo test -p rumble --all-targets` → 315 passed, `cargo clippy
-p rumble --all-targets` → only the pre-existing warning on `chat::model::CodeBlock` (not touched, per
explicit instructions to every agent). Every single bullet in PLAN.md honestly declares what remains untested and why (almost always: real `gpui`/`cpal` surface, the same exemption already established by the project).

## Post-hoc consistency correction (this session, after the pipeline completed)

The STEP 9 description in PLAN.md still mentioned "audio device selection" and "local shortcuts"
as its original scope — both now covered by STEP 7.1/7.2. Updated the STEP 9 entry so as not to
repeat them, leaving open only a possible general shortcut framework for actions other than PTT (mute/deafen), UI preferences, per-OS config format/path.

## Note on commit numbering

The individual agents labeled their commits "STEP 7.2" for the most part, but two (quality/latency
preset, backend selection) self-assigned "STEP 7.3"/"STEP 7.4" in the commit message,
probably judging their own work substantial enough to deserve a number of its own — while
PLAN.md documents them all anyway as bullets inside a single "STEP 7.2" section. A cosmetic inconsistency
only in the commit messages (the git history was never rewritten so as not to violate the convention "never amend/
rebase other agents' commits in the same session"), not in the content or the documentation.

## Open notes for subsequent STEPs

- STEP 8 (server list & favorites) remains the natural next step — not touched by this step,
  identity/audio devices/DSP now all have a real UI that STEP 8 can build on (identity
  dropdown in the "add favorite" form).
- Known limit documented inline (not resolved): a `KeyCombo` with modifiers can remain "stuck"
  if the user releases the modifier before the main key during PTT — the case without
  modifiers (the default) does not suffer from it.
- Voice quality bitrate/preset apply only to the next connection, never hot — a real limit
  of `librumble` (no accessor on `VoiceSession`'s internal `Encoder`), not of rumble.
