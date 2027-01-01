#!/usr/bin/env python3
"""Make rumble's notification sounds, crates/rumble/assets/sounds/*.ogg.

Usage:
    python3 scripts/generate_sounds.py                # all of them
    python3 scripts/generate_sounds.py SelfMute ...   # only these

Needs only Python and ffmpeg. The files are named after the events of the official client (Log::MsgType), with the two sounds of push to
talk and SpeakingWhileMuted besides.

How they are meant to sound:
- Soft sine tones with a weak harmonic, a gentle start and a short decay. No square or sawtooth waves.
- Each event has a motif of two to four notes of its own on a pentatonic scale, so that it can be told from the others. Arriving goes up,
  leaving goes down.
- What matters more (errors, kicks, refusals) is lower and darker, not louder or shriller.
- All are rather quiet, with peaks of about -13 to -18 dBFS.
"""
import array
import math
import subprocess
import sys
import tempfile
import wave
from pathlib import Path

SAMPLE_RATE = 44100
SOUNDS = Path(__file__).resolve().parent.parent / "crates/rumble/assets/sounds"

# The major pentatonic scale, in semitones within an octave.
PENTATONIC = [0, 2, 4, 7, 9]


def frequency(step):
    """Of a step of the scale. 0 is C4, negative steps are below it."""
    octave, degree = divmod(step, len(PENTATONIC))
    return 261.63 * 2 ** ((PENTATONIC[degree] + 12 * octave) / 12)


def envelope(n, attack_s):
    attack = max(1, min(int(attack_s * SAMPLE_RATE), n))
    tail = n - attack
    env = [(i / attack) ** 1.5 for i in range(attack)]
    env += [math.exp(-5.0 * i / max(1, tail - 1)) for i in range(tail)]
    fade = min(int(0.004 * SAMPLE_RATE), n)
    for i in range(fade):
        env[n - fade + i] *= 1 - i / fade
    return env


def note(freq, duration, dark):
    n = int(duration * SAMPLE_RATE)
    samples = []
    for i, level in enumerate(envelope(n, attack_s=min(0.015, duration * 0.2))):
        phase = 2 * math.pi * freq * i / SAMPLE_RATE
        value = math.sin(phase) + 0.16 * math.sin(2 * phase)  # like a bell
        if dark:
            value = (value + 0.35 * math.sin(phase / 2)) * 0.85  # an octave below, for warmth
        samples.append(value * level)
    return samples


def motif(base, steps, durations, dark, salience):
    """`steps` are relative to `base`, in steps of the scale. `durations` are in seconds, one for each step."""
    gap = [0.0] * int(max(0.003, min(0.01, min(durations) * 0.2)) * SAMPLE_RATE)
    samples = []
    for step, duration in zip(steps, durations, strict=True):
        if samples:
            samples += gap
        samples += note(frequency(base + step), duration, dark)
    peak = max(abs(s) for s in samples) + 1e-9
    scale = 10 ** (-13 / 20) * (0.55 + 0.45 * salience) / peak
    return [s * scale for s in samples]


def write_ogg(path, samples):
    pcm = array.array("h", (int(max(-1.0, min(1.0, s)) * 32767) for s in samples))
    with tempfile.NamedTemporaryFile(suffix=".wav") as file:
        with wave.open(file.name, "w") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(SAMPLE_RATE)
            wav.writeframes(pcm.tobytes())
        subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-i", file.name, "-c:a", "libvorbis", "-qscale:a", "3", str(path)], check=True)


# The base step, the steps, their durations, whether it is dark, and the salience from 0 to 1.
EVENTS = {
    "DebugInfo":              (1,  [0, 2, 0],       [0.06, 0.06, 0.09], False, 0.15),
    "CriticalError":          (-6, [0, -1, -3],     [0.14, 0.14, 0.22], True,  0.95),
    "Warning":                (-6, [0, -2],         [0.13, 0.20],       True,  0.70),
    "Information":            (4,  [0, 1, 0],       [0.09, 0.09, 0.12], False, 0.20),
    "ServerConnected":        (0,  [0, 2, 4],       [0.10, 0.10, 0.16], False, 0.60),
    "ServerDisconnected":     (-3, [0, -2, -4],     [0.10, 0.10, 0.18], True,  0.60),
    "UserJoin":                (0,  [0, 1, 2],       [0.07, 0.07, 0.11], False, 0.25),
    "UserLeave":               (2,  [0, -1, -2],     [0.07, 0.07, 0.11], False, 0.25),
    "Recording":               (4,  [0, 0, 2],       [0.08, 0.08, 0.14], False, 0.50),
    "YouKicked":               (-6, [0, -1, -3, -5], [0.11, 0.11, 0.11, 0.22], True, 1.00),
    "UserKicked":              (-5, [0, -2, -4],     [0.11, 0.11, 0.18], True,  0.55),
    "SelfMute":                (1,  [0, -1, -2],     [0.08, 0.08, 0.13], False, 0.35),
    "OtherSelfMute":           (1,  [0, -1],         [0.09, 0.13],       False, 0.20),
    "YouMuted":                (-4, [0, -3, -1],     [0.10, 0.10, 0.16], True,  0.75),
    "YouMutedOther":           (2,  [0, -2, -1],     [0.09, 0.09, 0.13], False, 0.40),
    "OtherMutedOther":         (1,  [0, -1, 1],      [0.06, 0.06, 0.09], False, 0.15),
    "ChannelJoin":             (0,  [0, 1, 3],       [0.07, 0.07, 0.12], False, 0.22),
    "ChannelLeave":            (3,  [0, -1, -3],     [0.07, 0.07, 0.12], False, 0.22),
    "PermissionDenied":        (-5, [0, -1],         [0.12, 0.22],       True,  0.80),
    "TextMessage":             (4,  [0, 1, 0],       [0.05, 0.05, 0.08], False, 0.15),
    "SelfUnmute":              (0,  [0, 2, 3],       [0.08, 0.08, 0.13], False, 0.35),
    "SelfDeaf":                (2,  [0, -2, -4],     [0.09, 0.09, 0.14], False, 0.40),
    "SelfUndeaf":              (-2, [0, 2, 4],       [0.09, 0.09, 0.14], False, 0.40),
    "UserRenamed":             (1,  [0, 1, 0],       [0.08, 0.08, 0.10], False, 0.20),
    "SelfChannelJoin":         (0,  [0, 2, 4],       [0.09, 0.09, 0.15], False, 0.50),
    "SelfChannelJoinOther":    (1,  [0, 2, 3],       [0.09, 0.09, 0.15], False, 0.50),
    "ChannelJoinConnect":      (0,  [0, 1, 2, 4],    [0.07, 0.07, 0.07, 0.13], False, 0.30),
    "ChannelLeaveDisconnect":  (4,  [0, -1, -2, -4], [0.07, 0.07, 0.07, 0.13], False, 0.30),
    "PrivateTextMessage":      (4,  [0, 3, 1],       [0.08, 0.08, 0.13], False, 0.30),
    "ChannelListeningAdd":     (2,  [0, 1, 2],       [0.06, 0.06, 0.10], False, 0.20),
    "ChannelListeningRemove":  (4,  [0, -1, -2],     [0.06, 0.06, 0.10], False, 0.20),
    "PluginMessage":           (2,  [0, 1, -1],      [0.08, 0.08, 0.11], False, 0.15),
    # Still on the same note: nothing has changed, the user is still muted.
    "SpeakingWhileMuted":      (-1, [0, 0],          [0.10, 0.16],       True,  0.50),
    # Hardly noticeable, since they come with each press of the key.
    "PTT_On":                  (8,  [0, 2],          [0.035, 0.035],     False, 0.10),
    "PTT_Off":                 (10, [0, -2],         [0.035, 0.035],     False, 0.10),
}


def main():
    names = sys.argv[1:] or list(EVENTS)
    unknown = [name for name in names if name not in EVENTS]
    if unknown:
        sys.exit(f"no such sound: {', '.join(unknown)}")
    for name in names:
        write_ogg(SOUNDS / f"{name}.ogg", motif(*EVENTS[name]))
        print(f"{name}.ogg")


if __name__ == "__main__":
    main()
