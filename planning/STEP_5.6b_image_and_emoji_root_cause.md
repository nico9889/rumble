# STEP 5.6b — Invisible images/emoji: real cause found (in two separate parts)

Status: **image resolved with a fix + regression test; emoji caused by a known limitation of upstream `gpui`,
not resolvable in `rumble`**.

Direct follow-up of STEP 5.6 (open note): the user provided `debug.log`, captured with
`RUST_LOG=debug` by sending a real message with an image and an emoji from the original client against
the real test server. The `incoming text message` line (added in STEP 5.6) made it possible to see
the *exact* HTML as it arrives on the wire, instead of continuing to test hypotheses on
hand-reconstructed strings.

## Image — real cause, empirically confirmed

The captured HTML: `<img src=data:image/webp;base64,UklGRr4D...` — **`src` is not quoted**.
The original client (`Log::imageToImg`, `mumble/src/mumble/Log.cpp:609`) always generates
`src=\"data:...\"` (quoted) — the bot sending this message ("Mello") is not the original
client and does not use them.

Verified with a direct test (later converted into a regression test): with an unquoted `src`,
`scraper`/`html5ever` (a standards-compliant HTML5 parser, unlike Qt's much more permissive
`QTextDocument::setHtml`) absorbs the self-closing slash (`/>`) into the value of the attribute
itself — in the tokenizer state "attribute value (unquoted)" only whitespace or `>`
terminate the value, `/` has no special meaning. Result: the base64 payload captured by
`el.attr("src")` is **one `/` character longer** than the true payload, the length is no longer a multiple of
4 and the base64 decoding fails silently — the image disappeared entirely, with no errors.

Fix in `chat::sanitize::decode_data_image`: if the normal decoding fails, retry with any
trailing `/` removed from the payload — **only as a fallback**, never unconditionally (an already
valid payload can legitimately end in `/`, an ordinary base64 character; a dedicated test
verifies that this case is not corrupted by the fallback). 2 new regression tests (one reproduces
exactly the bot's bug, the other verifies that a legitimate payload ending in `/` is not
touched).

## Emoji — real cause, but not resolvable in `rumble`

`debug.log` shows, for the CJK text ("【犀羅】..."), a successful font resolution explicitly logged
by `cosmic_text::font::fallback`: `"Failed to find preset fallback for [Han]
locale 'it-IT', used 'Droid Sans Fallback'"`. For the 👋 emoji, **no equivalent success line
ever appears** — only a handful of failed attempts (`FreeSans`, `DejaVu Sans Mono`, `FreeMono`,
`Noto Sans Symbols2`) and then silence.

Cause isolated by reading the vendored source of `gpui` (not hypothesized): `gpui`'s
`platform/linux/text_system.rs:424-427` contains an explicit workaround, commented by `gpui`'s own
authors:
```rust
// HACK: Prevent crash caused by variation selectors.
if glyph.glyph_id == 3 && is_emoji {
    continue;
}
```
When a glyph resolves to id 3 in a font recognized as "NotoColorEmoji"
(`check_is_known_emoji_font`, same line), `gpui` silently discards it to avoid a crash
related to variation selectors (`U+FE0F` and the like). On this system, evidently, this
workaround also discards real emoji glyphs (not just the variation selector), making them invisible
without any error or failure log — 100% consistent with what was observed.

**This is a limitation/bug of `gpui` itself (upstream), not something that can be fixed in
`rumble`'s code.** `gpui` is pinned to `=0.2.2` in `Cargo.toml` — it was not verified whether newer
versions resolve this specific case (updating the dependency is a separate decision, not taken
in this STEP).

## Test coverage

`cargo test --package rumble`: **166 tests**, all passing (+2 compared with STEP 5.6: the two new
regression tests on the unquoted attribute bug). `cargo clippy`: no new warnings. `cargo build`:
clean.

## Side note: `ServerConfig` now decoded by `librumble`

In the meantime the user updated `librumble` (in parallel) to decode the whole message
catalog, including `ServerConfig` — what was planned in STEP 5.7. On the `rumble` side: `net::bridge.rs`
forwards `Message::ServerConfig` as a new `NetEvent::ServerConfig`, with a `tracing::debug!` on
`allow_html` at the point of receipt (sufficient for the current diagnosis — the hypothesis "the server does not
allow HTML" is excluded anyway: the message with the image arrived in full, the problem was
only in the parsing). All the other new message types (`UdpTunnel`, `BanList`, `Acl`, etc.) remain
ignored for now (no consumer yet) — **STEP 5.7 in the plan is therefore considered completed**
for the minimal scope that this diagnosis needed; the remaining `ServerConfig` fields
(`message_length`, `max_users`, etc.) remain an open note for when they will actually be needed.

## Open notes for the following steps

- Verify whether a newer version of `gpui` resolves the discarded emoji glyph problem —
  requires a separate decision about updating the dependency (pinned to `=0.2.2`).
- If the problem persists, consider whether to report it upstream to the `gpui` project.
- `ServerConfig` fields beyond `allow_html` (message_length, image_message_length, max_users,
  recording_allowed, max_bandwidth) not yet modeled/used.

## Update (2026-12-12): the emoji diagnosis re-checked against `gpui-pre` 0.3.15

Asked by the owner whether the emoji limitation above still holds. Findings, from source and from a probe:

- **The likely real cause in `gpui` 0.2.2 was a different line.** `gpui-0.2.2/src/platform/linux/text_system.rs:239-243`
  removed from the font database every face that has no glyph for `'m'`
  (`self.font_system.db_mut().remove_face(font.id())`). Noto Color Emoji has no Latin glyphs, so once its family was
  loaded it was deleted, and cosmic-text's fallback could no longer find any emoji font: this matches the log above (a
  few failed fallback attempts for 👋, then silence) better than the `glyph_id == 3` hack, which only drops one glyph
  id and was an inference, not an observation.
- **`gpui-pre-wgpu` 0.3.15 (what rumble builds on since STEP 9.3) no longer removes the face**
  (`cosmic_text_system.rs:420-432`: "Don't remove the face from the font database. Arabic, Devanagari and emoji fonts
  often have no Latin glyphs, and they are exactly what cosmic-text falls back to"), and it adds per-codepoint fallback
  spans that keep ZWJ sequences together (`compute_run_spans`). The `glyph_id == 3` hack is still there
  (`cosmic_text_system.rs:811-813`).
- **Probe** (a temporary test, not committed): `CosmicTextSystem::new("IBM Plex Sans")` on Ubuntu 24.04 with
  `fonts-noto-color-emoji`, laid out with DejaVu Sans and Inter as the primary font:
  - "hi 👋 ok": 👋 shapes to Noto Color Emoji glyph 567, `is_emoji = true`;
  - 👨‍👩‍👧 (ZWJ sequence): one Noto Color Emoji glyph (2112), `is_emoji = true`;
  - 🎵: Noto Color Emoji glyph 420, `is_emoji = true`;
  - 😀 and ❤️ came from DejaVu Sans, which has its own monochrome glyphs for them: they show, but in black and
    white, and U+FE0F (emoji presentation) does not move ❤ to the colour font.
  No glyph was dropped. Rasterization was not checked (no GPU here): colour glyphs go through swash's
  `ColorOutline`/`ColorBitmap` sources when `is_emoji` is set (`cosmic_text_system.rs:532-536`).
- **Conclusion:** the limitation recorded above no longer applies to the current dependency, as far as shaping goes;
  the owner's live check of a chat message with emoji confirms it or not. Remaining known gap: characters that the
  primary or an earlier fallback font covers in monochrome (😀, ❤️ with DejaVu) are not shown in colour.

### Upstream issues (searched 2026-12-12)

- The font-removal cause is upstream's zed-industries/zed#61660 ("fonts without a Latin 'm' glyph are removed from the
  font database, making emoji and symbol fonts unusable"), fixed by zed-industries/zed#65269 (drop the removal, keep the
  check for primary fonts); `gpui-pre` 0.3.15 carries that fix, as the source above shows.
- **A second cause remains on Fedora 43 and later:** Fedora ships Noto Color Emoji as a COLRv1 font, and gpui's Linux
  rasterizer asks swash (0.2.10 in rumble's lock) for `ColorOutline`, `ColorBitmap`, then `Outline`; swash draws
  COLRv0 and bitmap (CBDT) colour glyphs, not COLRv1, so the emoji is shaped but nothing is drawn and nothing is
  logged (zed-industries/zed#42255, zed-industries/zed#51171, zed-industries/gpui#86; a proposed fix routes COLRv1
  glyphs to a dedicated renderer, zed-industries/zed#66365, not in `gpui-pre` 0.3.15). The probe above passed because
  Ubuntu's Noto Color Emoji is the CBDT build. Users' workaround upstream: install the CBDT build of
  `NotoColorEmoji.ttf` in the user font directory, or a fontconfig rule that rejects the COLRv1 file.

### Bundled emoji font: studied, not adopted (owner, 2026-12-12)

A probe (branch `wip/emoji-probe`, since deleted) checked whether rumble can bundle a vector emoji font for Linux:

- swash 0.2.10 draws COLRv0 and CBDT colour glyphs; a COLRv1 font gives empty bounds (Fedora's failure, reproduced).
- With stock `gpui-pre` 0.3.15 a bundled font is not used as is: the system Noto Color Emoji wins on family name
  and load order, user fallbacks go through the Latin 'm' check and are dropped, and colour drawing needs the
  PostScript name `NotoColorEmoji`. A COLRv0 font (OpenMoji 17, Twemoji Mozilla) draws only after renaming it and
  mapping 'm' to a blank glyph, or with a patched `gpui-pre-wgpu`.

The owner chose neither a patched `gpui-pre` nor a renamed font: rumble waits for upstream COLRv1 rendering
(zed-industries/zed#66365) to reach a `gpui-pre` release. Until then emoji stay invisible on Linux systems whose
emoji font is COLRv1 only (Fedora 43 and later); re-check on each `gpui-pre` bump.

Related upstream change, checked 2026-12-13: zed-industries/gpui#417 (merged 2026-12-12, not yet in a `gpui-pre`
release) stops shaping COLRv1-only glyphs as colour emoji on Linux and draws them as text in the text colour, and
expands an emoji outline fallback to black instead of overrunning the colour atlas (gpui#388). It adds no COLRv1
renderer. Noto Color Emoji's COLRv1 build has empty outlines (the probe above got empty bounds from the outline
fallback), so on Fedora emoji are expected to stay invisible after it; the fix to wait for remains COLRv1 rendering.

### In the Flatpak (checked 2026-12-24)

The Flatpak does show emoji on Fedora. Its runtime (`org.freedesktop.Platform` 26.08) has a Noto Color Emoji of its own, with bitmaps (CBDT),
in a folder that comes before the fonts of the system. What remains there: emoji that a text font such as DejaVu also has (❤, 😍) are drawn
in black and white. Outside the Flatpak nothing has changed.
