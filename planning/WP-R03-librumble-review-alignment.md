# WP-R03 — rumble: alignment to the 2026-12-11 librumble review (stub)

**Status:** Stub, scope only (2026-12-12). Waits for librumble to merge the fixes; the pin moves when the owner says so.
**Origin:** librumble review `porting/reviews/2026-12-11-rust-review.md` (librumble PR #10), fixed in librumble by the
review session in two waves; librumble WP-L06 (PR #11, certificate pins). rumble is pinned to librumble `c156822`
with default features (`legacy-udp` on).

## Wave 1 (additive in librumble): move the pin, adopt the fixes

- **L1** stack overflow in the legacy varint decoder, reachable through `decode_tunnel_packet_into`
  (`net/voice.rs`) from a pre-1.5 server or one that claims to be: fixed in librumble, taken with the pin.
- **L5** one Opus decoder per server-chosen sender, unbounded (`forget_sender` runs only on `UserRemove`): adopt the
  library's bound.
- **L9** `connect_host` used without a per-address connection budget: adopt the library's hook if it fits.
- **L11** `late`/`lost` counters shown as `u32::MAX` in the statistics.
- **L10 / WP-L06** common certificate verification (see below).

## Certificate trust (WP-L06)

rumble already asks the user about unknown and changed server certificates (STEP 8.3): it connects with librumble's
accept-any verifier, reads the leaf certificate after TLS, compares its SHA-256 (over the leaf DER) with
`trust_store.rs` per `host:port`, and on an unknown or changed digest stops before the Mumble handshake (no
credentials sent) and shows `ui/cert_trust.rs` ("Untrusted certificate", with the fingerprint; accepting stores the
pin and retries). Differences from the official client (`ServerHandler.cpp:560-607`) to close with WP-L06:

- A certificate with a valid PKIX chain is accepted without asking (upstream); rumble asks today on first use.
- Verification moves into the TLS verifier (`pin_or_pkix_server_certificate`) instead of after the handshake;
  `CertificatePinMismatch { presented_pin, .. }` feeds the existing dialog.
- `CertificatePin` (`sha256:<hex>` over the leaf DER) replaces rumble's own digest computation; the store of
  accepted pins stays in rumble, with its existing file and per-`host:port` key (same digest, so no migration of
  values; only the format of the stored string to check).

## Wave 2 (API changes, coordinated pin move)

- **L3** `Credentials` with redacted, zeroized secrets (the struct literal in `net/bridge.rs` breaks).
- **L6** bound on the handshake state. **L7** `#[non_exhaustive]` error enums (exhaustive matches to update).
- **L15** `Channels` in `Encoder::new`.

## Later

- **A1** a common server-state model in librumble that would replace much of `state/roster.rs`; rumble and the bot
  differ today on removing an occupied channel (rumble cascades, the bot reparents to the root). Separate plan.
