> Moved from the `near` repository (`docs/plans/WP-R02-rumble-tunnel-and-udp.md` at `b6a213c`) on 2026-12-05: plans and decisions live in the repository they are about. Paths inside the text are the original ones in `near`; ADR numbers are kept as stable names.

# WP-R02 — rumble: plaintext tunnel voice and the official client's UDP policy (stub)

**Status:** Stub, scope only. This WP is planned after WP-L02 lands in librumble (ADR-0015) and rumble's pin can move
to it. No tasks yet.
**Target repository:** `rumble` (GPLv3), currently at `96284a6`, pinning librumble `67c1594`.
**Origin:** ADR-0014 D16 and D11 (rev. 4), ADR-0015.

## Scope

rumble behaves differently from the official Mumble client in two places, and both are wrong:

1. **Tunnelled voice is encrypted.**
   - rumble sends the OCB2-encrypted UDP packet through the TCP `UDPTunnel` (`rumble/net/bridge.rs:930-933`).
   - It decrypts incoming tunnel payloads (`:1048-1056`) and counts every failure towards its resync policy, so
     tunnelled voice from others also triggers resync requests.
   - Upstream sends and reads tunnelled voice as plaintext (`mumble@08ac9b7:src/mumble/ServerHandler.cpp:333-353,
     674-684`), and Murmur does the same (`src/murmur/Server.cpp:1180-1183, 1780-1800`).
   - Consequence: rumble's voice is lost whenever UDP is unavailable.
   - Fix: use librumble's `encode_tunnel_audio_frame_into`, `decode_tunnel_packet[_raw]` and `MAX_UDP_PACKET_SIZE`
     (ADR-0015 D-L1, D-L9, D-L10).
2. **Confirm-first UDP policy.**
   - rumble's `UdpPolicy` (`rumble/net/voice.rs:323-385`) starts on the tunnel, probes UDP every 1 s until
     confirmed, then every 5 s, and falls back after 10 s without a UDP pong.
   - The official client instead:
     - starts optimistically on UDP, unless UDP was remembered as broken for the server (`ServerHandler.cpp:120, 830`,
       `Database.cpp:774-790`);
     - sends a UDP ping with every TCP ping, and only while on UDP (`:631-644`);
     - falls back when, on a TCP pong after 20 s, the local or the remote good-packet count is 0;
     - returns to UDP when both counts exceed 3 (`:704-727`).
   - The owner judges rumble's policy wrong; rumble should adopt the upstream rule, as librumble-bot does
     (ADR-0014 D11).

## Also in scope

- Moving rumble's librumble pin to WP-L02's last commit. This also brings rumble the bot client type (unused) and
  lenient decoding.
- Reviewing rumble's `ResyncPolicy` against upstream's rule: on a UDP decryption failure, request a resync if the last
  good packet and the last request are both older than 5 s (`ServerHandler.cpp:270-279`).

## Non-goals

- Any rumble feature work beyond the two corrections above.

## To be decided when planned

- Whether rumble persists "UDP broken per server" as upstream does in its database.
- How the UDP-state change is shown in the UI.
- The verification approach: build-level only, as WP-L01 R1, or a check against the approved Murmur image.
