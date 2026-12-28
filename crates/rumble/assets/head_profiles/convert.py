#!/usr/bin/env python3
"""Makes the head profiles of this folder from the SOFA files of the SADIE II database. See README.md.

Usage: convert.py FOLDER_WITH_SOFA_FILES [NAME...]     needs numpy and h5py
"""
import sys
from pathlib import Path

import h5py
import numpy as np

ELEVATIONS = np.arange(-90, 91, 15)
AZIMUTHS = np.arange(48) * 7.5  # clockwise from the front
TAPS = 64
FFT = 1024
OVERSAMPLING = 8
PEOPLE = 3


def load(path):
    """The impulse responses in [elevation][azimuth][ear], ear 0 on the left."""
    with h5py.File(path) as sofa:
        license_text = sofa.attrs["License"]
        license_text = license_text.decode() if isinstance(license_text, bytes) else str(license_text)
        assert "Apache" in license_text, f"{path}: {license_text[:80]}"
        assert sofa["Data.SamplingRate"][()].item() == 48000
        assert not sofa["Data.Delay"][()].any()
        directions = sofa["SourcePosition"][()]
        responses = sofa["Data.IR"][()]
    grid = np.empty((len(ELEVATIONS), len(AZIMUTHS), 2, responses.shape[-1]))
    for e, elevation in enumerate(ELEVATIONS):
        for a, azimuth in enumerate(AZIMUTHS):
            # Azimuths of the database go counterclockwise. Those of the poles mean nothing.
            aside = abs((directions[:, 0] + azimuth + 180) % 360 - 180) * (abs(elevation) != 90)
            grid[e, a] = responses[np.argmin(aside + 1000 * abs(directions[:, 1] - elevation))]
    return grid


def minimum_phase(magnitude):
    cepstrum = np.fft.irfft(np.log(np.maximum(magnitude, 1e-6)), FFT)
    window = np.zeros(FFT)
    window[0] = window[FFT // 2] = 1
    window[1 : FFT // 2] = 2
    return np.fft.irfft(np.exp(np.fft.rfft(cepstrum * window)), FFT)


def convert(grid):
    """Splits each response into its delay and a short filter, without what is the same for every direction."""
    spectrum = np.fft.rfft(grid, FFT)
    magnitude = np.abs(spectrum)
    # The delay is where the response fits best on its own version without any.
    fine = FFT * OVERSAMPLING
    below_3_khz = np.fft.rfftfreq(FFT, 1 / 48000) < 3000
    match = np.fft.irfft(spectrum * np.conj(np.fft.rfft(minimum_phase(magnitude))) * below_3_khz, fine)
    delay = match[..., : fine // 4].argmax(-1) / OVERSAMPLING
    # In a few directions a reflection fits better: the delay of the directions around is taken there.
    around = np.median([np.roll(np.pad(delay, ((1, 1), (0, 0), (0, 0)), "edge"), (e, a), (0, 1))[1:-1] for e in (-1, 0, 1) for a in (-1, 0, 1)], axis=0)
    delay = np.where(abs(delay - around) > 3, around, delay)
    delay -= delay.min()
    # The loudspeaker, the ear canal and the microphone sound the same from everywhere.
    weight = np.cos(np.radians(ELEVATIONS))[:, None, None, None] + 0.01
    common = np.sqrt((magnitude**2 * weight).sum((0, 1, 2)) / (weight.sum() * len(AZIMUTHS) * 2))
    common = np.maximum(common, common.max() * 10 ** (-30 / 20))
    taps = minimum_phase(magnitude / common)[..., :TAPS].copy()
    taps[..., -16:] *= np.cos(np.linspace(0, np.pi / 2, 16)) ** 2
    return delay, taps


def write(path, delay, taps):
    assert delay.max() < 64 and abs(taps).max() < 4, (delay.max(), abs(taps).max())
    path.write_bytes(np.round(delay * 256).astype("<u2").tobytes() + np.round(taps * 8192).astype("<i2").tobytes())
    print(path.name, path.stat().st_size, "bytes, largest delay", round(delay.max() / 48, 2), "ms, largest value", round(abs(taps).max(), 2))


def character(taps):
    """What tells two heads apart: the levels between 3 and 14 kHz in front, beside and behind, in dB."""
    level = 20 * np.log10(np.abs(np.fft.rfft(taps[3:10], 256)) + 1e-3)[..., 16:75]
    return level.ravel()


def main():
    folder = Path(sys.argv[1])
    heads = {path.stem: convert(load(path)) for path in sorted(folder.glob("*.sofa"))}
    chosen = sys.argv[2:]
    if not chosen:
        # The two artificial heads, then the people who are the least like those chosen before.
        chosen = ["D1", "D2"]
        while len(chosen) < 2 + PEOPLE:
            far = {n: min(np.std(character(t) - character(heads[c][1])) for c in chosen) for n, (_, t) in heads.items()}
            chosen.append(max(far, key=far.get))
            print(chosen[-1], {n: round(float(d), 1) for n, d in far.items()})
    for number, name in enumerate(chosen, 1):
        print(name, end=": ")
        write(Path(__file__).parent / f"{number}.bin", *heads[name])


if __name__ == "__main__":
    main()
