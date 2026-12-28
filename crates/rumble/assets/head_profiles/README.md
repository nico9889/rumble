# Head profiles

How a sound from each direction reaches the two ears of five heads. rumble uses them for positional audio with headphones
(`src/audio/head.rs`).

| Profile | Head in the database |
| --- | --- |
| 1 | D1, artificial head Neumann KU 100 |
| 2 | D2, artificial head KEMAR |
| 3 | H19, a person |
| 4 | H11, a person |
| 5 | H12, a person |

## Source

The [SADIE II database](https://zenodo.org/records/12092466), version 2-2, by Cal Armstrong, Lewis Thresh and Gavin Kearney.
Copyright 2018, University of York. Licensed under the Apache License 2.0 (`LICENSE.txt`). The files here are a changed version: fewer
directions, shorter filters, delay and filter apart, without the sound of the measuring equipment.

Take the files from there: some copies elsewhere name a non-commercial license.

`convert.py` makes them again from the files `*_48K_24bit_256tap_FIR_SOFA.sofa`, each renamed to the name of the head:

```bash
python3 convert.py FOLDER D1 D2 H19 H11 H12
```

Without names it picks three people itself: those who differ most from the heads chosen before them.

## Format

For 13 elevations (from below, -90 degrees, upward in steps of 15) and 48 azimuths (clockwise from the front, in steps of 7.5), the left ear
and then the right one. Everything is little-endian. First all delays, `u16` in 1/256 of a sample at 48 kHz. Then all filters, 64 values of
`i16` each, where 8192 stands for 1.
