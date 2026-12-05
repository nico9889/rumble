# rumble: design, UX and accessibility review of the desktop UI

- **Scope:** `crates/rumble/src/ui/*.rs`, `crates/rumble/src/main.rs`, and the user-visible strings in `state/roster.rs` and `net/bridge.rs`. Compared against `planning/PLAN.md` ("Linee guida UI/UX", l. 111-182), the STEP 5.x/8.x/9.x notes and the upstream Qt client (`origin/HEAD`).
- **Snapshot:** `rumble` HEAD `e6c7b3b`. No source files were modified during the review, so every `file:line` refers to that commit. Theme values come from `gpui-component` `bc174a7` (`crates/ui/src/theme/default-theme.json` and `default-colors.json`) and from the 22 bundled theme files in `crates/rumble/assets/themes/`.
- **Method:** I reviewed the code only. I did not build the app or take screenshots: a `gpui` build is very slow and another agent was building in a separate worktree. Each contrast ratio below is computed from the actual hex values with the WCAG 2.x relative-luminance formula (script: `planning/reviews/tools/contrast.py`, bundled-theme sweep: `planning/reviews/tools/themes.py`). Findings marked "verify" need a quick check on a real build or platform.
- **Skills applied:** design-critique, accessibility-review (WCAG 2.1 AA), ux-copy, design-system audit, and the language-independent rules of clean-design: a fixed design line and audience, and no decorative symbols.

---

## 1. Summary

The codebase follows its own UI rules carefully. Chrome colours come from theme tokens (one exception), dialogs consistently use `AlertDialog`, icons come from one Lucide-style set, sections have visible boundaries, and there are no emoji or decorative glyphs in labels. Some flows are already solid: the quit-while-connected confirmation, the external-link warning, and the "Remove favorite?" dialog (its copy is a model to reuse elsewhere).

The main gaps are not visual polish. They fall into four areas.

1. **Feedback and safety in core flows.**
   - Typed chat text is silently thrown away when you are not in a channel.
   - An identity, which holds the private key behind your registered accounts, is deleted with one click and no confirmation.
   - The main window never shows which server you are on, or whether a connection is in progress or has failed. Connection errors land in the chat log of the main window, not in the Server List window where you clicked Connect.
   - Push-to-talk, the default transmit mode, has no on-screen indicator or hint. It also stops working while the chat box has focus.
2. **Keyboard and screen-reader access.**
   - The pinned `gpui` now integrates AccessKit (`role`, `aria_label`, ...), but rumble never sets a role or label (0 hits for `aria_|role(` in `src/`).
   - Every icon-only button (mute, deafen, disconnect, scroll to bottom, close, save) has no accessible name, because `gpui-component`'s `Button` derives `aria_label` only from `.label()`, not from `.tooltip()` (`button/button.rs:469`).
   - The roster cannot be used from the keyboard: joining a channel needs a double-click, and its menus open only on right-click.
3. **Contrast in the default light theme and in most bundled themes.**
   - Your own chat bubbles and other people's bubbles use tokens that are identical in both default themes (1.00:1) and almost identical (at most 1.5:1) in all 37 bundled theme variants.
   - Timestamps inside bubbles reach 4.35:1. Status text fails: errors 3.76:1, "(active)" 2.28:1, warning 1.92:1.
   - The "talking" ring is 2.18:1 and is conveyed by colour alone.
   - 163 of 360 hash-generated username colours fall below 4.5:1 in light mode.
4. **Consistency.**
   - The same concept goes by four names: "Server List", "Connect...", "Saved servers", "Favorite".
   - Three different error-display patterns.
   - Destructive actions are confirmed in some places and not in others.
   - Casing and ellipses are mixed ("Add Favorite..." vs "Add favorite", `...` vs `…`).
   - System and local notices are all labelled "Server:".

The findings table has 35 findings: 7 High, 20 Medium, 8 Low.

---

## 2. Design line and audience (clean-design check)

- **Design line:** `gpui-component`, whose default theme is shadcn/ui "neutral" (`default-theme.json:4-6`), is the design system in practice. PLAN.md fixes how it is used (tokens, `Root`, `TitleBar`, icons) but never names it as *the* design line, gives no date it was last checked, and does not say what to do where it conflicts with Qt parity. **Recommendation:** add one short paragraph to the "UI/UX guidelines" section of PLAN.md:
  - name the design line ("gpui-component / shadcn neutral, sentence case, Lucide icons");
  - name the audience (voice-chat users, often gaming or keyboard-driven, mixed technical skill, people who use bundled dark themes, and some screen-reader users);
  - fix the tone and the verbs for the main actions (Connect, Disconnect, Join, Mute, Deafen, Trust).
- **Decorative symbols:** no emoji or bullet glyphs in labels. Two text separators remain:
  - em dashes as clause separators in about 15 UI strings (for example `settings.rs:730, 762, 1464, 1490, 1515, 1599`, `audio_wizard.rs:530`, `server_list.rs:409`, `main.rs:676`);
  - a "#" prefix on channel names (`chat.rs:1084, 1175`, `roster_actions.rs:448`), which comes from IRC/Discord, not Mumble.

  Both are minor. Rewrite the em-dash sentences as two sentences (see section 5). Keep or drop the "#" deliberately.
- **Copy leaking implementation detail:** for example "('host' in cpal terms)", "settings.toml", "the previous mixer", "probability (0-1)". See section 5.

---

## 3. Findings

Severity: **High** blocks a task, loses data, or excludes a group of users. **Medium** is real friction or a WCAG AA failure with a workaround. **Low** is polish. Effort: S is under 1 hour, M is under 1 day, L is more than 1 day.

| ID | Sev | View, file:line | Issue | Recommendation | Effort |
|---|---|---|---|---|---|
| F01 | High | Chat, `chat.rs:773-787` | When `my_channel_id()` is `None` (not connected, or still syncing), the message is not sent but the input is cleared anyway (`set_value("")` runs unconditionally). The typed text is lost with no feedback. | Clear only after a successful send. While not connected, disable the input (or keep the text) and show "Not connected" in the placeholder, as Qt does (`MainWindow.cpp:550, 3886`). | S |
| F02 | High | Settings > Identity, `settings.rs:419-433` | "Delete" removes the identity file, which holds the private key that servers use to recognise your registered account, with no confirmation and no undo. The safer "Remove favorite" does confirm (`server_list.rs:233`). | Confirm with an `AlertDialog`: title "Delete identity “{label}”?", description "Servers where you registered with this identity will no longer recognise you. This can't be undone.", buttons "Delete identity" (danger) and "Cancel". Optionally offer "Export first". | S |
| F03 | High | Main window, `main.rs:228-231`, `server_list.rs:217-222`, `main.rs:353-362`, `net/bridge.rs:604-718` | There is no persistent connection status anywhere: the title bar always says "Rumble". Clicking **Connect** gives no "Connecting…" state. If the connection fails, the Server List stays open with nothing in it and the reason goes to the chat log of the main window, labelled "Server:". | Show the server name and state in the title bar or roster toolbar (Connecting…, Connected to X, Disconnected). Show a busy state on the Connect button, and show failures inline in the Server List (it already has a `last_error` slot, `server_list.rs:~165`). | M |
| F04 | High | Global, `main.rs:185-199`, `net/voice.rs:77-79`, `state/settings.rs:167-171`, `audio_wizard.rs:407-414` | Push-to-talk is the default mode, bound to F8, and works only while the main window has focus (a documented platform limitation). It is also suppressed whenever the compose box has focus, which is the natural state after chatting. Nothing on screen shows the transmit mode, the PTT key, or "you are transmitting". The wizard's last screen does not mention the key. A new user can speak and nobody hears them. | (a) Add a transmit indicator to the roster toolbar showing the mode, the key ("Hold F8 to talk") and a live state. (b) While composing, suppress only combinations that would type text (bare printable keys), not F-keys or modifier combinations. (c) Mention the key on the wizard's Done screen. (d) State the window-focus limit on the Shortcuts page. | M |
| F05 | High | A11y, `roster.rs:348-388`, `chat.rs:1012-1014`, `talking_ui.rs:235`, `image_viewer.rs:356-379` | Icon-only buttons rely on `.tooltip()`. `gpui-component`'s `Button` sets `aria_label` only from `.label` (`button/button.rs:469-471`), so screen readers announce "button" with no name (WCAG 4.1.2). Mute and deafen also expose `aria_selected` rather than a toggled state. | Upstream a fallback in `Button` (tooltip text, or a new `.aria_label()` builder, since `Button` is not `StatefulInteractiveElement`), or patch it in place. Expose mute and deafen as toggles (`aria_toggled`). | S (patch) / M (upstream) |
| F06 | High | Roster, `roster.rs:321-330, 423-447, 570-576` | The roster is a `uniform_list` of `ListItem`s with no focus handle and no key handling. Joining a channel requires a double-click and the menus open only on right-click (no Menu key or Shift+F10). Joining, moving, kicking and messaging are mouse-only (WCAG 2.1.1). | Make the list focusable: arrow keys move the selection, Left/Right collapse or expand, Enter joins a channel or opens a message to a user, Menu or Shift+F10 opens the context menu. Expose list and tree-item roles and names. | L |
| F07 | High | A11y (tree), whole `ui/` | rumble never sets `role`, `aria_label` or `aria_*` (grep: 0 hits). The chat log is a custom `StyledText` and selection renderer (`chat.rs:89-140`), so it likely exposes no readable structure. Incoming messages are not announced (no live region). The VU meters expose no value. | Give the chat log a `List`/`Log` role with one item per message (accessible name "Alice, 12:03: text"). Set roles and values on the VU bars (`ProgressIndicator`, `aria_numeric_value`) and on roster rows. Announce new messages politely. Test with Orca, NVDA and VoiceOver. | L |
| F08 | Medium | Roster and Talking UI, `roster.rs:529`, `talking_ui.rs:276-277` | The talking state is a 2 px `success` ring: 2.18:1 against the sidebar in the light theme (needs 3:1, WCAG 1.4.11), colour-only (1.4.1) and very small. | Use a stronger and redundant cue: a thicker ring in a darker green (`green-700` gives 5.0:1 on `#fafafa`), or a speaking icon or bold name next to the ring. Make it a theme-aware token. | S |
| F09 | Medium | Chat, `chat.rs:899-901` | `own_bubble_bg = accent` and `other_bubble_bg = muted`. These are identical in both default themes (1.00:1) and differ by at most 1.5:1 in every bundled theme (section 4.2). Bubbles also sit at 1.09:1 against the light background. Own and other messages are told apart only by alignment. | Use a distinct token for your own bubble, such as `primary` with `primary_foreground`, or `accent` mixed toward `primary`. Or drop bubble backgrounds and rely on alignment plus the name. | S |
| F10 | Medium | Chat, `chat.rs:1194-1195, 1149-1150` | The timestamp and the "To #channel" badge are `text_xs` in `muted_foreground` on the bubble: 4.35:1 in default light, and below 4.5:1 in 32 of 37 bundled variants. | Use `foreground` at reduced weight, or pick the badge or timestamp colour per bubble background. Do not use `text_xs` for information you need to read. | S |
| F11 | Medium | Chat, `chat.rs:1281-1290` | Hash-generated name colours use HSL L=0.38 in light mode: 163/360 hues are below 4.5:1 on `muted` (minimum 2.87:1 at the yellow hue 60). In dark mode (L=0.68) 27/360 hues fail (minimum 4.04:1 near blue). | Generate the colour in OKLCH or HSLuv at a fixed perceived lightness, or clamp: lower L until the contrast against the actual bubble colour is at least 4.5. | S |
| F12 | Medium | Status text, `settings.rs:375, 407, 581, 691, 839-842`, `server_list.rs:~169`, `keystroke_capture.rs:158` | Status text uses raw `danger`, `success` and `warning` background tokens as text colours. Light theme: danger 3.76:1, "(active)" 2.28:1, warning 1.92:1, recording text 3.39:1. | Use a shared inline-alert pattern: an icon plus `foreground` text on a tinted surface (`gpui-component` has `Alert`), or a darker variant (`red-700`, `green-700`, `yellow-800`). Show "Active" as a badge. | M |
| F13 | Medium | Chat, `chat.rs:1259-1270` | Every system line starts with a bold "Server:", but most of them are produced by the client: "Voice unavailable", "No confirmed UDP path…", protocol violation, join/leave/mute events, connection errors. | Drop the label, or distinguish "Server message" from client notices (no label, or an icon). The line's muted styling already sets it apart. | S |
| F14 | Medium | Chat, `chat.rs:638, 775` | The compose placeholder "Message…" does not say where the text goes. It always goes to your current channel, never to the roster selection. Qt says "Type message to channel '%1' here" (`MainWindow.cpp:3892-3896`). | Use a dynamic placeholder: "Message #{channel}" when connected, "Not connected" when disconnected. | S |
| F15 | Medium | Server List > Add/Edit favorite, `server_list.rs:324, 511-532` | No validation: an empty name, host or username is saved, and a non-numeric or out-of-range port is silently replaced by 64738. The user finds out only when the connection fails. | Validate before OK: host is required; port must be 1-65535 (show the error under the field); fall back to the host when the name is empty. Disable "Add/Save" until the form is valid. | S |
| F16 | Medium | Server List, `server_list.rs:160-185, 405-440` | There is no empty state on first launch, only an "Add Favorite..." button below an empty area. Rows cannot be connected by double-click or Enter. The identity choice is a stack of toggle buttons with no single-choice role. | Empty state: "No saved servers. Add a server to connect." with the primary button inside it. Double-click or Enter on a row connects. Use a radio group or dropdown for the identity. | M |
| F17 | Medium | Cert trust, `cert_trust.rs:43, 147, 171`; Audio wizard, `audio_wizard.rs:118, 375` | Fixed 480×440 and 480×420 windows with `overflow_hidden` and no scrolling. The changed-certificate view (two wrapped SHA-256 digests plus the open details accordion) and the wizard's Test screen (text, switch, mode, threshold, two meters) can clip, especially with larger text or display scaling (WCAG 1.4.4 and 1.4.10). | Make the body `overflow_y_scroll` and keep the action row pinned. Size the window to its content or make it resizable. | S |
| F18 | Medium | Cert trust, `cert_trust.rs:123-137, 194-199` | "Accept" and "Reject" do not say what happens (connect now? trust permanently?). The first-time and changed-certificate cases share one layout, and there is no explanation of why the certificate is untrusted (self-signed, expired, wrong host). | Buttons: "Trust and connect" and "Don't connect". For a changed certificate, use a stronger headline ("This server's certificate has changed") with "This could mean someone is intercepting the connection." Keep the danger styling on the trust button and default focus on "Don't connect". | S |
| F19 | Medium | App menu, `app_menu.rs:145-166` | On macOS the first menu becomes the application menu, so "Server" with Connect and Disconnect would sit under "rumble" (verify). There is no Quit, About or Help item. The "Settings" menu contains "Settings...". Disconnect is enabled when not connected. | Add a platform app menu (About, Settings…, Quit) first on macOS. Rename the second menu "Configure" (Qt parity) or "Tools". Disable Disconnect when not connected. Show the bound shortcuts as menu accelerators. | M |
| F20 | Medium | Kick/Ban, `roster_actions.rs:78-86, 284-300` | Ban looks the same as Kick: title "Ban Alice", OK "Ban", no description of the consequences and no danger styling. The reason field has only a placeholder. An empty reason produces "…by Bob: ." (`state/roster.rs:619-630`). | Description: "Alice will be disconnected and can't rejoin until the ban is lifted." Use a danger button ("Ban user") and a visible "Reason (optional)" label. Drop ": {reason}" when the reason is empty. | S |
| F21 | Medium | Audio wizard, `audio_wizard.rs:371, 386, 399-414, 555` | The title is "Welcome to rumble" and the copy says "This only runs once", even when the wizard is opened later from the menu. There is no Skip or Cancel. "Step 1 of 4" counts the welcome screen. The VAD threshold is a raw 0-1 number field, while Qt uses a slider on the meter. | Title "Audio setup". Drop "only runs once". Add "Skip". Show the threshold as a draggable marker or slider on the voice-activity bar (the marker already exists, `vu_meter.rs:149`). | M |
| F22 | Medium | VU meter, `vu_meter.rs:168-193` | It uses base palette tokens (`blue`, `green`, `red`, `yellow`) instead of semantic ones. Red means "too loud" on the mic bar but "not detected" on the VAD bar. In light mode the green and yellow fills reach only 2.63:1 and 2.41:1 against their 20% tracks. | Use semantic tokens (`success`, `warning`, `danger`) with one consistent meaning (red = problem) and add a text state: "Too quiet", "Good", "Too loud", "Speech detected". | S |
| F23 | Medium | Talking UI, `talking_ui.rs:203-213, 253-257` | Only current talkers are listed, so rows pop in and out every phrase. When nobody talks, the window shows only a small muted channel name. Qt keeps silent users visible for a configurable time and can keep the local user visible (`TalkingUI.cpp:407-409, 694`). | Keep recent talkers for a few seconds (dimmed when silent) and always show yourself. Add an empty line: "No one is talking". | M |
| F24 | Medium | Placeholders, `roster_actions.rs:285, 319`, `settings.rs:641`, `server_list.rs:288-292 vs 333-337` | Some inputs use the placeholder as the only label (kick reason, local nickname, import password: WCAG 3.3.2). In the favorite form, every placeholder repeats its visible label ("Name"/"Name"). | Visible labels everywhere. Use placeholders only for format hints (for example "mumble.example.org") or leave them empty. | S |
| F25 | Medium | Naming, `app_menu.rs:149`, `server_list.rs:161, 180, 233`, `settings.rs:579-590` | One concept, four names: menu "Connect...", window "Server List", Settings group "Saved servers", items "Favorite". The Settings "Servers" page is a storage toggle plus a sentence pointing elsewhere. | Pick one: "Servers" (window "Servers", button "Add server…", dialog "Remove server?"). In Settings, replace the pointer sentence with an "Open server list" button. | S |
| F26 | Medium | Roster, `roster.rs:58, 290` (PLAN.md:246 open note) | Channels cannot be collapsed or expanded: `collapsed` is never written. Large servers produce long trees. | Add a chevron toggle per channel with children, plus keyboard Left/Right (pairs with F06). | M |
| F27 | Medium | Shortcuts, `keystroke_capture.rs:166-176`, `settings.rs:1071-1078` | A binding cannot be cleared ("Not set" can't be restored). The same long description is repeated on all 7 rows. The window-focus limit is not stated. | Add a "Clear" button. Show the description once at group level, plus "Shortcuts work only while the rumble window is focused." | S |
| F28 | Low | Context menus, `roster_actions.rs:166-174, 248-254` | 9 disabled stub items in the user menu and 6 in the channel menu. This was a deliberate STEP 8.1 parity decision, but it doubles menu length and invites clicks that do nothing. | Consider hiding the stubs until STEP 11, or at least grouping them at the end (they already are). Revisit when a menu passes about 15 items. | S |
| F29 | Low | Local volume, `roster_actions.rs:369-386` | The slider has no current-value readout, only the "0% / 100% / 200%" tick text, and no reset to 100%. | Show "{n}%" next to the title, and add "Reset" or a 100% detent. | S |
| F30 | Low | Chat, `chat.rs:1000-1002` | "Clear" empties the log with no undo (same as Qt). | Acceptable for parity. Optionally rename it "Clear chat log" and support undo through a toast. | S |
| F31 | Low | Image viewer, `image_viewer.rs:270, 290-301` | Zoom works only with the mouse wheel: no keyboard (+/-/0), no zoom level shown, no "fit". The backdrop is hard-coded `rgba(0x000000cc)`. | Add key bindings and a "100%/Fit" control. Use `cx.theme().overlay` (or document the exception: a content backdrop, not chrome). | S |
| F32 | Low | Copy consistency, many | `...` (`app_menu.rs:149-162`, `roster_actions.rs:78-158`, `server_list.rs:180`, `settings.rs:527`) mixed with `…` (`chat.rs:638`, `roster_actions.rs:404, 440`). "Listening..." uses an ellipsis on a non-command. Title Case ("Add Favorite...", "Select All", "Move Here", "Local Mute") mixed with sentence case ("Add favorite", "Copy message"). | Sentence case everywhere except proper nouns. `…` only on commands that open a further dialog. Section 5 has the full list. | S |
| F33 | Low | Connection errors, `net/bridge.rs:604, 619, 634, 711-718` | The text is raw and technical: "TCP connect to h:p failed: …", "invalid server hostname …", "TLS handshake failed: …". | What happened, then the likely fix: "Can't reach mumble.example.org:64738. Check the address and your connection." Keep the technical detail in an expandable row or the debug log. | M |
| F34 | Low | Roster, `roster.rs:319-341` | When disconnected the sidebar is blank, with a disabled Disconnect button. There is no empty state. | Show "Not connected" with a "Connect…" button. | S |
| F35 | Low | Settings copy, `settings.rs:369, 575, 730, 791, 830, 1515, 1552` | Long descriptions with jargon (cpal "host", mixer, VAD, AGC, "probability (0-1)", bps). "Keychain" is macOS terminology but the toggle exists on Windows and Linux. The "applied immediately" / "takes effect on the next connection" notes are hand-written per item. | Shorten (section 5). Say "system credential store", or per-OS "Keychain", "Credential Manager", "Secret Service". Use a small consistent "Applies on next connection" badge. | M |

---

## 4. Accessibility (WCAG 2.1 AA)

### 4.1 Contrast, default themes (computed)

Light is "Default Light" and dark is "Default Dark" from `gpui-component` `bc174a7`. Text needs 4.5:1 (3:1 for large text); UI parts and graphics need 3:1.

| Element (where) | Foreground | Background | Ratio | Required | Result |
|---|---|---|---|---|---|
| Body text | `#0a0a0a` | `#ffffff` | 19.80 | 4.5 | Pass |
| Roster names on sidebar | `#171717` | `#fafafa` | 17.18 | 4.5 | Pass |
| Channel row text on `secondary` | `#171717` | `#e5e5e5` | 14.23 | 4.5 | Pass |
| System lines and host:port (`muted_fg` on bg, `chat.rs:1259`, `server_list.rs:174`) | `#737373` | `#ffffff` | 4.74 | 4.5 | Pass (narrowly; `text_xs`) |
| Bubble timestamp and badge (`muted_fg` on `muted`/`accent`) | `#737373` | `#f5f5f5` | **4.35** | 4.5 | **Fail** |
| Own bubble vs other bubble background | `#f5f5f5` | `#f5f5f5` | **1.00** | distinguishable | **Fail** (alignment only) |
| Bubble vs log background | `#f5f5f5` | `#ffffff` | 1.09 | (decorative) | weak |
| Talking ring (`success`) on sidebar | `#22c55e` | `#fafafa` | **2.18** | 3.0 | **Fail** |
| "(active)" (`success` text) | `#22c55e` | `#ffffff` | **2.28** | 4.5 | **Fail** |
| Error text (`danger`) | `#ef4444` | `#ffffff` | **3.76** | 4.5 | **Fail** |
| Shortcut "recording" text on 8% danger tint | `#ef4444` | tint | **3.39** | 4.5 | **Fail** |
| Stereo warning text (`warning`) | `#eab308` | `#ffffff` | **1.92** | 4.5 | **Fail** |
| Danger button text (Delete, Remove, Accept) | `#ef4444` | ~20% tint | **≈2.89** | 4.5 | **Fail** (gpui-component default) |
| Warning button text ("Cancel" while recording) | `#eab308` | ~20% tint | **≈1.68** | 4.5 | **Fail** (approximate; same tint pattern) |
| Status icons (`muted_fg`) on sidebar | `#737373` | `#fafafa` | 4.54 | 3.0 | Pass |
| Input border | `#e5e5e5` | `#ffffff` | **1.26** | 3.0 | **Fail** (upstream theme) |
| Focus ring (`ring`) | `#0a0a0a` | `#ffffff` | 19.80 | 3.0 | Pass |
| VU fill green-600 vs its track | `#16a34a` | 20% tint | **2.63** | 3.0 | **Fail** |
| VU fill yellow-600 vs its track | `#ca8a04` | 20% tint | **2.41** | 3.0 | **Fail** |
| VU fill blue-600 / red-600 | | | 3.89 / 3.52 | 3.0 | Pass |
| Chat link vs body text | `#0a0a0a` | `#0a0a0a` | 1.00 | underline needed | Pass (underlined, `chat.rs` `Inline::Link`) |
| **Dark:** body text | `#fafafa` | `#0a0a0a` | 18.97 | 4.5 | Pass |
| Dark: `muted_fg` on `muted` | `#a3a3a3` | `#262626` | 6.00 | 4.5 | Pass |
| Dark: own vs other bubble | `#262626` | `#262626` | **1.00** | distinguishable | **Fail** |
| Dark: talking ring | `#4ade80` | `#0a0a0a` | 11.36 | 3.0 | Pass |
| Dark: error text | `#f87171` | `#0a0a0a` | 7.16 | 4.5 | Pass |
| Dark: input border | `#2f2f2f` | `#0a0a0a` | **1.48** | 3.0 | **Fail** (upstream theme) |
| Username colours, light (L=.38 on `#f5f5f5`) | 360 hues | | 2.87-10.13 | 4.5 | **163/360 fail** |
| Username colours, dark (L=.68 on `#262626`) | 360 hues | | 4.04-11.13 | 4.5 | **27/360 fail** |

### 4.2 Bundled themes (all 37 variants)

The sweep uses the tokens each theme defines; a "-" means the theme inherits the value.

| Check | Result |
|---|---|
| Body text on background | All pass. Lowest: Solarized Light 4.99, Everforest Light 5.18. |
| `muted_fg` on background (system lines, host:port) | **23/37 below 4.5.** Worst: Catppuccin Latte 2.20, Molokai Dark 2.45, Solarized Light 2.48, Ayu Dark 2.40. |
| `muted_fg` on `muted` (timestamps in bubbles) | **32/37 below 4.5.** Only Catppuccin Frappe and Macchiato, Fahrenheit, Flexoki Dark and macOS Classic Dark pass. |
| `accent` vs `muted` (own vs other bubble) | **All 37 at or below 1.50:1** (Aurora Light and Catppuccin Mocha are 1.00). |
| `danger` as text on background (where defined) | 6 of 11 that define it fail (Fahrenheit 1.85, Hybrid Light 2.34, Everforest Light 2.66, Gruvbox Light 3.03, Alduin 3.11, Asciinema 4.36). |

Most of this comes from `muted_foreground` being designed for secondary hints, not for text people must read. rumble uses it for timestamps, channel badges, system lines and certificate digests. Two options:

- use `foreground` with a lighter weight for content that must be readable;
- add a runtime check that darkens `muted_fg` until it reaches 4.5:1 against the surface it sits on.

### 4.3 Keyboard and focus

| Element | Tab | Enter/Space | Esc | Arrows | Notes |
|---|---|---|---|---|---|
| Roster toolbar buttons | yes (Button `tab_stop`) | yes | n/a | no | no accessible name (F05) |
| Roster rows | **no** | **no** | n/a | **no** | double-click and right-click only (F06) |
| Context menus | n/a | yes once open | yes | yes | can't be opened from the keyboard |
| Chat log | focusable (`chat.rs:943`) | n/a | n/a | no | no visible focus indicator; Ctrl+C works; selection is mouse-only |
| Chat input | yes | send / Shift+Enter newline | n/a | yes | blocks *all* shortcuts including PTT (F04) |
| Chat sender name and channel badge (clickable) | **no** | **no** | | | `on_mouse_down` divs (`chat.rs:1121-1157`) |
| Links in chat | **no** | **no** | | | mouse only |
| Dialogs (`AlertDialog`) | yes | OK | yes when `overlay_closable` | n/a | the link-warning dialog deliberately has no Esc and no close button; fine |
| Image viewer | focus set on open | n/a | closes | **no** zoom/pan | F31 |
| Keystroke capture | yes | Record | cancel | n/a | no Clear (F27) |
| Server List rows | Connect/Edit/Remove buttons only | | | | no row-level activation (F16) |
| Talking UI | opens without focus (`focus: false`), by design | | | | fine |

Global shortcuts are window-local and documented as a STEP 12 limitation. Section 3, F04, has the in-app consequences.

### 4.4 Target size

- Icon buttons use `gpui-component`'s Medium size, 32×32 px (`button.rs:497`). That passes 2.5.8 (24 px, WCAG 2.2 AA) but not 2.5.5 (44 px, AAA).
- `.small()` buttons in Server List and Settings are 24 px tall: they pass, but they are the minimum.
- The clickable sender name and "To #channel" badge are `text_xs` divs, about 16 px tall: below 24 px.
- The talking-UI drag area and close button are 28 px; acceptable.

### 4.5 Resize and zoom

- **Fixed-size windows that clip** (F17): cert trust, audio wizard.
- The roster panel can't go below 180 px (`main.rs:236`), so long names clip with no tooltip.
- Chat bubbles cap at 50% of the panel width (`max_w_1_2`), which gets very narrow at 200% text size. Consider `max_w` in rem with a 50% floor.

### 4.6 Screen reader

The pinned `gpui` integrates AccessKit (`gpui/src/_accessibility.rs`, with `accesskit_unix`, `accesskit_windows` and `accesskit_macos` dependencies). `gpui-component` sets roles on Button, Input and menu items. rumble adds nothing (F05, F07). Expected announcements:

| Element | Announced as now (expected) | Issue |
|---|---|---|
| Mute toggle | "button, selected" | no name, wrong state type |
| Disconnect | "button" | no name |
| Roster channel or user row | probably unlabelled group or text | no tree semantics, no state (talking, muted) |
| Chat message | text runs, if exposed at all | no sender, time or message grouping; no live announcement |
| VU meter | nothing useful | no value |
| Cert details accordion | gpui-component default | probably fine |

---

## 5. UX copy

Voice: plain, neutral, imperative for commands, sentence case, no first person, no "—" clause joins.

| file:line | Current | Proposed |
|---|---|---|
| `chat.rs:638` | Message… | Message #{channel} (connected) / Not connected (disconnected) |
| `chat.rs:1267` | Server: (on every system line) | *(no label)*, or "Server" only for real server text messages |
| `chat.rs:1067` | someone | an unknown user |
| `chat.rs:1175` | To #{name} (Tree) | To #{name} and subchannels |
| `chat.rs:1084` | (to #{name}, tree) | (to #{name} and subchannels) |
| `chat.rs:579-583` | Open external link / You are about to open an external site from chat: | Open link? / This link opens in your browser: |
| `chat.rs:585` | Don't ask me again | Don't ask again |
| `chat.rs:993` | Select All | Select all |
| `chat.rs:1000` | Clear | Clear chat log |
| `main.rs:439-440` | Disconnect and quit? / You're still connected to a server. Quitting will disconnect you. | Quit rumble? / You'll be disconnected from {server}. Buttons: Quit / Cancel |
| `main.rs:592` | Protocol violation: server sent remove for an occupied channel. Disconnecting. | Disconnected: the server sent invalid data (removed a channel that still had users). |
| `main.rs:664` | Voice unavailable: {reason} | Voice isn't available: {reason} |
| `main.rs:676` | No confirmed UDP path to the server — voice is using a slower TCP fallback. | Voice is running over TCP because UDP is blocked. Audio may lag. |
| `net/bridge.rs:604` | TCP connect to {h}:{p} failed: {e} | Can't reach {h}:{p}. Check the address and your network. |
| `net/bridge.rs:619` | invalid server hostname "{h}": {e} | "{h}" isn't a valid server address. |
| `net/bridge.rs:634` | TLS handshake failed: {e} | Couldn't set up a secure connection to the server. |
| `net/bridge.rs:708` | According to the server's configuration, your username is considered invalid. | This server doesn't accept that username. |
| `net/bridge.rs:713` | Your account information can not be verified currently. Please try again later. | The server can't verify your account right now. Try again later. |
| `state/roster.rs:619-630` | …by {actor}: {reason}. (empty reason gives ": .") | …by {actor}. / …by {actor}: {reason} |
| `state/roster.rs:365` | {name} connected and entered channel. | {name} connected and joined the channel. |
| `app_menu.rs:149` | Connect... | Connect… (opens "Servers") |
| `app_menu.rs:153, 157` | Settings > Settings... | Configure > Settings… (Qt parity) |
| `app_menu.rs:162` | Audio Setup Wizard... | Audio setup… |
| `server_list.rs:161` | Server List | Servers |
| `server_list.rs:180` | Add Favorite... | Add server… |
| `server_list.rs:233-234` | Remove favorite? / This removes '{name}' and its saved password, if any. This cannot be undone. | Remove “{name}”? / Its saved password is deleted too. This can't be undone. Buttons: Remove / Cancel |
| `server_list.rs:358` | You have a Mumble link on your clipboard for {h}:{p}. / Fill / Discard | Mumble link found on the clipboard: {h}:{p}. / Use link / Ignore |
| `server_list.rs:408-409` | Use global identity (none set — connects anonymously) | Default identity (none set, connects without a certificate) |
| `server_list.rs:288-292` | placeholders Name / Host / Port / Username | none, or hints: "My server" / "mumble.example.org" / "64738" |
| `server_list.rs:127` | Unable to load the identity to use for '{name}': {e} | Can't load the identity for “{name}”: {e} |
| `roster_actions.rs:67` | Move Here | Move to my channel |
| `roster_actions.rs:115, 125, 139, 148, 158` | Local Mute / Local Ignore / Local Volume... / Local Nickname... / Send Message... | Mute for me / Ignore messages / Volume… / Set nickname… / Send message… |
| `roster_actions.rs:105` | Priority Speaker | Priority speaker |
| `roster_actions.rs:79, 86` | Kick {name} / Ban {name} (OK "Kick" / "Ban") | Kick {name}? / Ban {name}? with description; OK "Kick user" / "Ban user" (danger) |
| `roster_actions.rs:285` | placeholder Reason (optional) | label "Reason (optional)", no placeholder |
| `roster_actions.rs:456` | Include sub-channels | Include subchannels |
| `cert_trust.rs:125-136` | Certificate changed / The server at {h}:{p} presented a certificate different from the one you previously trusted. | This server's certificate has changed / {h}:{p} is using a different certificate than last time. Someone could be intercepting the connection. Connect only if the server admin confirmed the change. |
| `cert_trust.rs:133-135` | Untrusted certificate / …Review the certificate below before trusting it. | Unverified server / rumble can't confirm the identity of {h}:{p}. Check the fingerprint with the server admin before trusting it. |
| `cert_trust.rs:194-197` | Reject / Accept | Don't connect / Trust and connect |
| `audio_wizard.rs:371` | Welcome to rumble | Audio setup |
| `audio_wizard.rs:400-402` | Before you connect to a server, let's pick your microphone… This only runs once — you can always change these later from Settings. | Choose your microphone and speakers and check that they work. You can change them later in Settings. |
| `audio_wizard.rs:530` | Turn this on, then speak into your microphone — you should hear yourself through your speakers. | Turn on, then speak. You should hear yourself. |
| `audio_wizard.rs:545` | Listening... / Hear yourself | Hear yourself (one switch label for both states; the switch shows on/off) |
| `audio_wizard.rs:410-413` | You're all set / …push-to-talk any time from the Settings window. | Audio is ready / Hold {PTT key} to talk. You can change this in Settings. |
| `settings.rs:332` | Unable to migrate {n} {noun} — nothing was changed: {detail} | Couldn't move {n} {noun}. Nothing was changed. {detail} |
| `settings.rs:341, 553` | Use system Keychain | Store in the system credential store |
| `settings.rs:369` | (64-word paragraph) | Keeps private keys in the operating system's secure storage instead of a file. Turning this on or off moves all identities at once. |
| `settings.rs:407` | (active) | Active (as a badge) |
| `settings.rs:413` | Use this identity | Use |
| `settings.rs:419` | Delete (no confirmation) | Delete… (with confirmation, F02) |
| `settings.rs:506` | Import from Mumble backup | Import from Mumble |
| `settings.rs:587` | Manage the saved server list itself from the "Server" menu's "Connect..." window. | *(button)* Open server list |
| `settings.rs:730` | Audio backend ('host' in cpal terms) devices are opened through — applied immediately. Most platforms only ever offer one. | The audio system to use. Most computers have only one. |
| `settings.rs:762` | Microphone capture device — applied immediately. | *(drop; a label is enough)* |
| `settings.rs:791` | If the channel count changes, a call already in progress stays on the previous mixer until reconnection. | Changes apply after you reconnect. |
| `settings.rs:842` | Stereo is selected, but the current input device only has one channel — the same signal is duplicated… | This microphone is mono. Both channels will carry the same signal. |
| `settings.rs:1076` (×7) | Click Record, then press the key combination — Esc cancels and keeps the previous binding. | *(group description, once)* Select Record and press a key combination. Shortcuts work only while rumble is in front. |
| `settings.rs:1464` | How rumble decides whether to send captured audio — applied immediately, even during an active call. | When your microphone is sent. |
| `settings.rs:1515` | Only in "Voice activation" mode — minimum probability (0-1) for speech to be transmitted. | How sure rumble must be that you're speaking before it transmits. Higher means fewer false triggers. |
| `settings.rs:1552` | Low: 16kbps, 60ms/packet. Balanced: … | Low uses the least bandwidth, Ultra sounds best. Applies after you reconnect. |
| `keystroke_capture.rs:141` | Press a key... (Esc to cancel) | Press a key combination… |
| `keystroke_capture.rs:183` | Not set | Not set (keep) |
| `talking_ui.rs:204` | Not connected | Not connected (keep); add "No one is talking" for the empty connected state |
| `image_viewer.rs:370` | Close (Esc) | Close |

---

## 6. Design system and tokens

### 6.1 Token coverage

| Category | Status | Hard-coded or off-system values |
|---|---|---|
| Colours | Good: tokens everywhere | `image_viewer.rs:270` `rgba(0x000000cc)` (use `overlay`); `vu_meter.rs:170-193` uses the base palette (`blue`, `green`, `red`, `yellow`) instead of semantic tokens; `keystroke_capture.rs:158` ad-hoc `danger.opacity(0.08)`; `chat.rs:1281-1290` derives name colours outside the theme; status text uses `*_background` tokens as text colours (F12) |
| Semantics | Inconsistent | Own bubble = `accent`, other bubble = `muted` (identical values, F09); `secondary` (a button token) is used as the channel-row background (`roster.rs:422`) |
| Typography | Ad hoc | 50 `text_xs/sm/lg` uses, no named scale. Important text is set in `text_xs`: system lines, timestamps, digests, VU labels, local-volume ticks. Window titles: `text_sm` (most), `text_sm` + `SEMIBOLD` (main window "Rumble", `main.rs:230`). |
| Spacing | Mostly on scale | `gap_0p5`, `1`, `1p5`, `2`, `3` and `4` all appear for similar row and list spacing; Server List rows use `gap_2` while Settings identity rows use `gap_2` + `gap_1p5`, close enough. Magic px values: `TOP_BAR_HEIGHT` 56 (viewer) vs 28 (talking UI); 16 px tree indent; 160 px capture box; window sizes 480×420, 480×440, 560×640, 720×560, 260×320. |
| Icons | Good | One Lucide-style set, with the vendored icons documented. |
| Brand | Inconsistent | "Rumble" (`main.rs:230`), "rumble" (`audio_wizard.rs:371`, `settings.rs:1464`). |

### 6.2 Pattern consistency

| Pattern | Variants found | Standard to adopt |
|---|---|---|
| Destructive confirmation | Confirmed: remove favorite, quit while connected, reassign shortcut. **Not confirmed:** delete identity, ban, clear log | Confirm anything that is irreversible and affects identity or other users; title "Verb object?", the consequence, the action as the button label |
| Error display | (a) red inline text inside a settings group, (b) red text at the top of the Server List, (c) a chat-log line labelled "Server:" for connection errors | One inline alert component (icon + text + optional action) shown where the user acted |
| Empty state | Talking UI "Not connected"; Settings "No audio device available…"; none in Server List, roster or chat | One line with what's missing and how to add it, plus a primary button |
| Window chrome | Main, Settings, Servers, Wizard and Cert use `TitleBar`; Talking UI and Image viewer use custom top bars of different heights | Fine as a decision, but share one constant for the custom-bar height |
| Selection controls | Server List identity: stack of toggle buttons; Settings: dropdowns and switches; Wizard: dropdowns | Radio group or dropdown for single choice |
| Labels | Visible label + duplicate placeholder (favorite form); placeholder only (kick, nickname, password); label only (settings) | A visible label always; placeholders only for format hints |
| Casing | Sentence case in dialogs and settings; Title Case in context menus and some buttons | Sentence case |

### 6.3 What works well

- Strict token use, with the reasoning recorded in PLAN.md, and theme changes followed live in every top-level window.
- One dialog primitive (`AlertDialog`), with the reason it was adopted documented. Dialog titles are already mostly in sentence case.
- The "Remove favorite?" and "Shortcut already in use" dialogs: specific title, consequence, action. They are good templates.
- Link-open warning with "Don't ask again", and confirm-before-quit as a setting.
- Chat that follows new messages only when you are already at the bottom, plus a scroll-to-bottom affordance.
- Mute/deafen icons shared between the roster and the Talking UI (`ui/mod.rs:53-61`), and avatar decoding centralised.
- Section boundaries (sidebar tint and borders) follow PLAN.md's "distinguishable sections" rule.

---

## 7. Prioritized next steps

1. **Stop silent data loss and unconfirmed destruction (F01, F02).** About 1 hour total, highest value.
2. **Make connection and transmit state visible (F03, F04, F13, F14).**
   - A status line in the roster toolbar: server name, state, transmit mode with the PTT key and a live indicator.
   - Connection errors shown inline in the Servers window.
   - Fix the PTT-while-composing filter so it suppresses only text keys.
   - Show the target in the chat placeholder.
3. **Fix contrast at the token level (F08-F12, F22).**
   - One small `ui::colors` helper that picks readable foregrounds (a darker success, danger or warning colour for text, and `foreground` instead of `muted_fg` for content).
   - A distinct own-bubble token and a contrast-clamped username colour.
   - Re-run `planning/reviews/tools/themes.py` on the bundled themes after the change.
4. **Accessibility foundations (F05-F07).**
   - Patch or upstream `Button` so icon buttons get an accessible name (tooltip fallback), and use `aria_toggled` for mute and deafen.
   - Keyboard navigation for the roster (arrow keys, Enter, Menu key), together with collapse/expand (F26).
   - Roles and labels for the chat log, roster rows and VU meters; then a real screen-reader pass (Orca, NVDA, VoiceOver).
5. **Form and dialog hygiene (F15-F18, F20, F24, F27).** Validation, empty states, scrollable wizard and certificate bodies, clearer certificate and ban wording, visible labels, a Clear button for shortcuts.
6. **Copy and naming pass (F25, F32, F33, F35, section 5).**
   - One name for servers, sentence case and ellipsis rules.
   - Rewrite the network errors and shorten the settings descriptions.
   - Record the voice and verb rules in PLAN.md's UI/UX guidelines, together with the design line and audience (section 2).
7. **Parity and polish (F19, F21, F23, F28-F31, F34).** Platform app menu, wizard flow, Talking UI persistence, image viewer keys.
8. **Verify on a real build:**
   - macOS menu placement (F19);
   - how the AccessKit tree actually looks for chat and roster (F07);
   - clipping in the certificate and wizard windows at 150-200% scaling (F17).
