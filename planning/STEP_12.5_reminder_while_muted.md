# STEP 12.5: a sound for who speaks while muted

Asked for on 2027-01-01, for parity: the official client has the "Mute cue" (`AudioInput.cpp`, `bTxMuteCue`).

- **When:** the user begins to speak, by voice activation or with a key, while muted by themself or by the server. Again after five seconds while it
  goes on. Not while deafened and not while the push-to-mute key is held. All of this is as in the official client.
- **Different from the official client:**
  - Speech that began before muting does not count, so muting right after a sentence makes no sound.
  - Continuous transmission makes no sound, since it does not tell speech from silence. The official client would repeat it all the time.
  - No question at the first time: the sound has its switch with the others, in the Notifications settings ("Speaking while muted", on at first).
- **Sound:** `SpeakingWhileMuted.ogg`, made with `scripts/generate_sounds.py` like the others: two equal low notes (`-1, [0, 0], [0.10, 0.16], dark, 0.50`).
- **Also changed:** who is muted or suppressed by the server sends no voice any more and is not shown as talking; the server dropped that voice anyway. A
  user who muted themself does not hear the sounds of push to talk, since nothing is sent.

## Checked

Tests for what counts as speech while muted, and for the reminders over a whole connection. Live, by recording the output: none while not muted,
two in eight seconds of speech, one for a key press. Not tried live: muted by the server.
