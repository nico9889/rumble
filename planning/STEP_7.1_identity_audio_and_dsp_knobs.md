# STEP 7.1 — Initial identity and audio channel setup, DSP knobs

An intermediate step not originally planned (see PLAN.md), opened during the opening grilling of
STEP 8 ("Server list & favorites"): the question "does the add-favorite form already include an
identity picker?" revealed that neither identity management (backend ready since STEP 3, never wired to
a UI) nor audio device selection (in the original scope of STEP 9) existed yet, and that the temporary
env vars introduced by STEP 6b/6c (`RUMBLE_TRANSMIT_MODE`, `RUMBLE_VAD_THRESHOLD`, `RUMBLE_AEC`,
`RUMBLE_PTT_KEY`) remained the only way to configure the voice/DSP pipeline. The complete plan that emerged
from the grilling (including the "no `Arc<Mutex<VoiceOptions>>`" scheme, corrected at the explicit request of
the user) is recorded in the new STEP 7.1 paragraph of `PLAN.md`; this document describes its
implementation. **STEP 8 remains on hold**, resuming now that this step is closed.

## What was done

### Identity
- `main.rs::ensure_default_identity` — if `IdentityStore::list()` is empty at boot, silently generates
  a first identity (`store.generate("rumble")`) and marks it active in `SettingsStore`, an exact mirror of the
  original's silent `CertWizard::generateNewCert()` (`main.cpp`) — no forced wizard.
- New "Identity" page in `ui::settings`: list of identities (`IdentityStore::list()`), actions
  "Use this" (marks active, persisted in `Settings::active_identity_path`), "Delete", "Create new
  identity", "Import from Mumble backup" (visible only if `identity::find_official_backup()` finds
  the file — reuses `mumble_compat`, already ready since STEP 3, no changes there).
- `main.rs::auto_connect_identity_from_env` (the already-existing manual test hook) now, in the absence of an
  env-var override, falls back to the active identity chosen in `ui::settings` instead of "the first one in the
  store" — bringing the temporary hook closer to the real behavior STEP 8 will use.

### Audio devices
- New `audio::AudioController` (in `audio::mod`), replaces the `VoiceIo`+`VoiceEndpoints` tuple that
  `main.rs` kept since STEP 6b. `open()` opens input/output by name (or the system default if `None`,
  unchanged). `set_input_device`/`set_output_device` reopen **only** the affected `cpal` stream and
  inject the new end of the `rtrb` ring into the `Arc<Mutex<VoiceEndpoints>>` — the same `Arc` already
  shared with the network thread since STEP 6b, which notices nothing about the change.
- `audio::capture`/`audio::playback`: `build_input_stream`/`build_output_stream` (default device only)
  became `build_input_stream_on(device)`/`build_output_stream_on(device)`; the old
  "default only" variants were removed (no callers left — `AudioController` is the only
  point that opens streams, always passing an explicit `Device`).
- `audio::device`: `list_input_device_names`/`list_output_device_names` (enumeration), `input_device_by_name`/
  `output_device_by_name` (lookup by exact name, `DeviceNotFound` error if absent — never a silent
  fallback to a device different from the one requested). `Device::name()` (deprecated in `cpal` 0.17.3 in
  favor of `description().name()`) replaced by a small internal helper, to avoid a new warning.
- "Audio devices" page in `ui::settings`: two dropdowns (Input/Output) with "System default" +
  the real names enumerated by `cpal`; every change saves to `SettingsStore` **and** calls `AudioController`
  immediately (hot).
- **Accepted and declared limit** (in PLAN.md and in the code): if the new output has a different channel
  count from the previous one, the `Mixer` of an already-active connection (sized once at the
  start of the connection, `net::bridge::drive_connection`) stays on the old count until the
  next reconnection — audio degradation, not a crash. Same category as the absence of a resampler in
  STEP 6b.

### DSP knobs ("Voice" page)
- `audio::dsp::NsLevel` (Off/Low/Moderate/High/VeryHigh) — new, replaces the hardcoded
  `NoiseSuppressionLevel::High`. `DspStage::new` gains `ns_level`/`agc_enabled`/
  `agc_max_gain_db` parameters; `gain_stage` is now `Option<AudioProcessing>` (AGC can be disabled — previously always
  on).
- `net::voice::VoiceOptions` gains `ns_level`/`agc_enabled`/`agc_max_gain_db`; `TransmitMode`/
  `VoiceOptions`/`NsLevel` gain `Serialize`/`Deserialize` for direct persistence inside
  `state::settings::Settings` (no duplicate "shadow" enum for the UI — the UI translates only where needed,
  e.g. the separate field `Settings::ptt_key`, which is not part of `VoiceOptions`).
- `VoicePath::update_options` — rebuilds `dsp`/`transmit_mode`/`vad`/`vad_gate` in place; cheap
  (no device I/O, only `sonora` allocations).
- Exposed fields: transmit mode (Ptt/Voice/Continuous), PTT key, VAD threshold, echo cancellation
  on/off, noise suppression level, automatic gain control on/off + maximum gain (dB).
  Not a literal "slider" widget — `gpui_component::setting`'s `NumberInput` (stepper with min/max/step)
  covers the same use case (constrained numeric adjustment) without building a custom element.

### Hot application, without `Arc<Mutex<VoiceOptions>>`
Corrected during the grilling at the explicit request of the user ("using `Arc` is an anti-pattern in
Rust, check for other anti-patterns and avoid them") — the first proposal used `Arc<Mutex<VoiceOptions>>`,
replaced with the channel scheme already existing in `net::bridge`:
- `NetCommand::UpdateVoiceOptions(VoiceOptions)` — `command_loop` receives it on the already-existing channel and
  updates an owned (non-shared) local variable, used for every *new* connection.
- `ConnectionCommand::UpdateVoiceOptions(VoiceOptions)` — reaches the *active* connection exactly
  as `SetPushToTalk` already does, calling `VoicePath::update_options` inside the
  already-existing `drive_connection` loop.
- `NetworkBridge::set_voice_options` sends on **both** channels (a single call cannot
  reach both `command_loop`'s local variable and an active connection already in progress, since
  `command_loop` does not own a sender to the `ConnectionCommand` channel).
- `AudioController`'s `Arc<Mutex<VoiceEndpoints>>` **was not touched**: it is a legitimate case of `Arc`
  in Rust (state truly shared between the `cpal` callback thread and the network thread, with unpredictable
  lifetime — the `Arc` already existed since STEP 6b, this step *reuses* it, it does not introduce a new one).
  Verified that no other `Arc` was added in this step.

### UI
- `ui::settings` (new module): singleton window (`WindowHandle<Root>`, same recyclable pattern as
  `ui::image_viewer`), based on `gpui_component::setting::Settings` — paged sidebar + built-in
  search, never used before in this project, discovered by reading the vendored source (no
  "slider" widget in the `setting` module, only Switch/Checkbox/NumberInput/Input/Dropdown/Element — see
  above). Unlike `ui::talking_ui`/`ui::image_viewer` (custom chrome, no `Root`), this
  window uses `TitleBar`+`Root::new` like the main window, because the `Input`/`NumberInput`/
  dropdown fields of the `setting::Settings` widget are interactive `gpui-component` widgets that assume the window
  root is a `Root` (the same rule already in PLAN.md's "UI/UX guidelines") — it gains native
  minimize/maximize/close for free, no hand-made chrome.
- `ui::app_menu`: new "Settings..." item above the existing "Talking UI" toggle, opens/brings to the
  front the settings window. `init` gains two parameters (`net_bridge`, `audio_controller`).

## Deviations from the plan agreed in the grilling

- No deviation of substance. A single technical adjustment not re-discussed with the user (not a design
  change): the numeric knobs described as "sliders" in the grilling are rendered with `NumberInput`
  (stepper with min/max/step), the field type that `gpui_component::setting` natively offers for a
  constrained numeric adjustment — there is no literal slider in the `setting` module, and building a
  custom one (`SettingField::element`) for this sole purpose would have been an extra abstraction without a
  real need.

## Test coverage

244 tests in total (up from 239 before this step — 5 new):
- `net::voice`: `update_options_switches_transmit_mode_on_a_live_path`,
  `update_options_builds_a_vad_gate_only_under_voice_mode` — prove that the hot-apply really changes the
  observable behavior of an already-built `VoicePath`, not just that the field is assigned.
- `net::bridge`: `connection_command_update_voice_options_does_not_disrupt_a_live_voice_path` — a
  `ConnectionCommand::UpdateVoiceOptions` towards a connection with a real `VoicePath` (crypto/UDP,
  same rig as the already-existing CryptSetup test) does not break/block the connection.
- `state::settings`: `step_7_1_setters_persist_across_a_fresh_store` (every new setter saves
  and reloads correctly), `a_step_7_era_file_with_only_show_talking_ui_still_loads` (backward compatibility
  of a pre-STEP-7.1 `settings.toml` file — the crucial point of the choice of `#[serde(default)]` at container
  level instead of per individual field).
- `audio::dsp`: all existing tests updated to the new `DspStage::new` signature (no new
  test dedicated to `NsLevel`/disableable AGC — they are configuration variations of the same, already
  extensively tested pipeline, not new logic).

**Not tested, honestly declared**: `audio::AudioController`/`audio::device` (real `cpal` I/O,
real device enumeration) — no audio device in the build/CI environment (devcontainer),
the same exemption already accepted for `audio::capture`/`audio::playback` since STEP 6b. The
`ui::settings` UI itself (`gpui-component` rendering) — no dedicated `gpui::TestAppContext` test in
this step, unlike some earlier STEPs that had one for a specific bug to
reproduce; here there was no specific bug to isolate, only declarative UI surface on top of logic already
tested elsewhere (`SettingsStore`, `AudioController`, `VoicePath::update_options`).

## Live verification

Real startup (8s, inside the devcontainer, with `VK_ICD_FILENAMES` for the Vulkan software fallback
required in this environment — see `.devcontainer/README.md`) confirmed without panics: identity
silently auto-generated, `SettingsStore` loaded, no audio device available
in the sandbox environment handled correctly as a degradation (the same `WARN` message already present since
STEP 6b, only now emitted by `AudioController::open` instead of `open_voice_io`). **Not verified
live in this session** (environment without Wayland screen capture — `wlr-screencopy-unstable-v1` not
supported by the nested compositor used here): the real look/interaction of the three pages of the
Settings window (populated dropdowns, identity buttons, device hot-swap, DSP knobs that
actually change the sound). Requires visual confirmation by the user on a real display, same open-note
scheme already used for other UI STEPs (e.g. STEP 5.2).

## Open notes for subsequent STEPs

- STEP 8 (server list & favorites) resumes now: the "add favorite" form can finally include
  an identity dropdown (`IdentityStore::list()`), as agreed in the grilling.
- `AudioController::input_device_name`/`output_device_name` exist but do not yet have a caller
  (`#[allow(dead_code)]`, same treatment as `NetworkBridge::disconnect`) — `ui::settings` shows
  what is in `Settings` (persisted) instead of querying the controller for "what is actually open
  right now", which always stay in sync since `set_input_device`/`set_output_device` never
  fail partially. A future diagnostics panel might prefer the "live truth" source.
