# WP-R25: lost voice packets, and packets of constant size

**Status: done.** Decided by the owner on 2026-12-27, after `WP-R24-stereo.md` had shown that a missing packet leaves a hole of silence.

## Goal

A lost or late packet should be heard as little as possible, **without waiting longer for it** (low latency comes first) and without a change that the
official client would notice.

## What changed

- **D-1, receiving**: Opus fills in what is missing, from any client and with any quality preset.
  - Before a packet that comes after lost ones, up to 120 ms. The last lost one is recovered from the copy in this packet, if there is one; the others
    are made up. A packet that is only late still takes its place if it comes before that is played.
  - When a voice has nothing left to play although it has not ended, for at most 100 ms, in which it fades out. The time filled in this way counts for
    the packets that turn out to be lost, so the voice does not fall behind.
- **D-2, sending**: every packet also carries a small copy of the one before it, for an expected loss of 5 %. Not in the Ultra preset: Opus has no copies
  for low delay, and expecting losses only costs quality there. The official client makes up what is missing but does not use the copies; it plays
  such packets like all others.
- **D-3, sending**: all packets have the same size (constant bit rate), as in the official client. The size no longer says anything about what is said.

The Opus part is in librumble (WP-L14); here it is `JitterBuffer::push_concealed`, `JitterBuffer::conceal_starved` and `VoicePath::conceal_starved`.

## Measured

PESQ on speech, 40 kb/s, packets lost at random (up to about 4.6; only the differences count):

| | Nothing lost | 3 % | 10 % |
| --- | --- | --- | --- |
| Silence, as before | 4.50 | 3.03 | 1.77 |
| Made up | 4.50 | 3.51 | 2.43 |
| With copies | 4.48 | 4.30 | 4.07 |

Constant and variable bit rate do not differ audibly (4.49 and 4.50).

Live, with a real server and a sender that loses every tenth packet of two tones: before, 10 % of what reached the sound card was silence and the tones
were at less than half their level; after, no silence and the full level.

## Not done

- Music: the copies make it worse, since Opus leaves its music mode for them. Rumble sends voice; a mode for music is to be discussed with the owner.
- The expected loss stays fixed at 5 % (owner, 2026-12-27): with 10 % lost, expecting 10 % gives 4.11 instead of 4.07. The server reports how much is lost on the way to it (in its answer to the TCP ping), but not the losses on the way to
  each listener.
- Concealment with a neural network, and DRED: see WP-L14.
