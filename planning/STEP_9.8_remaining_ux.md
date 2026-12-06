# STEP 9.8 — Remaining UX items: transport icon, screen-reader roles, shortcut Clear, roster empty state — ✅ done (needs a live check)

Done on 2026-12-06 on work branch `wip/step-9.8` (worktree `wt-rumble-98`, from `origin/main` `096100d`). Sources:
the owner's amendment of WP-R02 R-D2 (2026-12-06), and the three findings STEP 9.5 left open from
`reviews/2026-12_ui_ux_review.md`: F07, F27 and F34. No `net/` change apart from the legacy-session case of §1; no
librumble change; the `mumble-client` pin is unchanged.


## Commits

| Commit | Item |
| --- | --- |
| `45e6c35` fix(roster): show the transport icon only while voice goes through TCP | owner amendment of R-D2, STEP 9.7 residual |
| `5448bcd` feat(a11y): expose the chat log and the VU meters to screen readers | F07 |
| `39b107b` feat(shortcuts): add Clear to key bindings and a Clear chat log shortcut | F27 |
| `651bfc4` feat(roster): show an empty state while there is no channel to list | F34 |

Each commit was checked with `cargo check --tests` on its own; the full gates ran on the last one.


## 1. Transport icon only over TCP (owner decision, amends WP-R02 R-D2) — `ui/roster.rs`, `ui/colors.rs`, `ui/assets.rs`, `net/voice.rs`, `net/bridge.rs`

- **Decision:** the icon is an extra and UDP is the normal case. Option (B) of R-D2 replaces (A): nothing is shown
  while voice goes over UDP, confirmed or not. Recorded in `WP-R02-rumble-tunnel-and-udp.md` (status and R-D2),
  `STEP_9.7_transport_policy.md` §5 and §9, and PLAN.md (STEP 9.7 note, decisions table).
- **What is shown** (own roster row only, after the name and the mute/deafen icon, unchanged otherwise):

  | State | Icon | Tooltip | End of the row's accessible name |
  | --- | --- | --- | --- |
  | UDP (confirmed or checking) | none | none | nothing |
  | Automatic fallback (any cause) | cable, warning colour | STEP 9.7's "Voice through TCP: …" texts | ", voice over TCP (fallback)" |
  | Force TCP | cable, normal colour | "Voice through TCP: Force TCP mode is on (Settings › Network)." | ", voice over TCP (Force TCP)" |
  | Pre-1.5 (legacy) server, any mode | none | none | nothing |

- **Accessible name, decided consistently with the icon:** the ", voice over UDP" suffix is gone; a screen-reader user
  hears the transport exactly when a sighted user sees the icon.
- **Legacy servers (STEP 9.7 residual):** `VoicePath::transport_state` now returns `None` on a session whose wire
  format is not protobuf, and `report_transport` sends nothing then, so `Roster::voice_transport` stays `None` and no
  icon appears, also under Force TCP. Before, the icon stayed "Voice over UDP (checking the connection)." for the
  whole connection. Done in `net/` rather than in the UI because the UI cannot tell a legacy server apart (the
  `VoiceUnavailable` notice only comes on the first refused send).
- `transport_icon` and `transport_tooltip` return `Option` (`None` for UDP). The `radio.svg` icon, its asset
  registration and `TransportIconTone::Muted` were removed; the bundled-theme contrast sweep now checks the two
  remaining tones (warning, normal) against the five roster row surfaces.

## 2. F07 — screen-reader roles and labels for the chat log and the VU meters — `ui/chat.rs`, `ui/vu_meter.rs`

What the kit allows (checked in `gpui-pre` 0.3.15 and `gpui-component`/`gpui-base` 0.12 sources):
`StatefulInteractiveElement::role`, `aria_label`, `aria_description`, `aria_numeric_value` and friends, and
`a11y_synthetic_children`, whose builder gives `&mut accesskit::Node` of the element itself. There is **no API for
AccessKit's `live` property**; GPUI Kit's own `LiveRegion` writes it in a custom `Element::write_a11y_info`. Plain
string children are kept out of the accessibility tree (the kit's `LiveRegion` doc says so), and rumble's chat text is
drawn by its own `SelectableTextRow` element, which has no role either.

- **Chat log:** the scroll container `chat-log` is `Role::Log`, named "Messages", and a polite live region: its node
  gets `live = Polite` through `a11y_synthetic_children(|tree| tree.parent_node().set_live(..))`. AccessKit's
  `live` is inherited, and its Linux and Windows adapters announce a node with a name that appears under a live node.
- **Messages:** each message is wrapped in a full-width `div` with id `("chat-message", index)`, `Role::ListItem` (the
  role GPUI Kit's `Message` doc suggests for transcript rows; its `MessageScroller` uses `Log` for the list) and an
  accessible name built by `message_accessible_name`:
  - "Alice (to #Lobby), 12:03: hello there" for a channel message (the channel, as the on-screen badge shows it),
    "Alice, 12:03: hello there" when no channel is known;
  - "Alice (to #Lobby, tree), 12:03: …" for a tree message, "To Bob, 12:03: hi" / "From Alice, 12:03: hi" for
    private messages;
  - "12:03: Connected." for a notice (no "Server" label, as on screen since F13).
  The text is the same plain text as "Copy message".
- **Own messages are not announced:** their item sets `live = Off` (the same hook), so sending does not read back
  what was just typed. They are still in the list.
- **VU meters:** GPUI Kit's `Progress` is already a `ProgressIndicator` node with the value 0-100; it now gets a name:
  "Mic level", and "Voice activity, threshold 60%" (the threshold marker is otherwise only drawn). The role stays
  `ProgressIndicator`: the kit sets it inside `Progress` and there is no override.

## 3. F27 — Clear for key bindings, and a Clear chat log shortcut — `ui/keystroke_capture.rs`, `ui/settings.rs`, `state/shortcuts.rs`, `state/settings.rs`, `main.rs`, `ui/chat.rs`

The review's F27 asks for a "Clear" button so a binding can be removed ("Not set" could not be restored). The brief
of this STEP also described F27 as a "Clear" shortcut for the chat log, integrated as a bindable action. Both were
done:

- **Clear button:** every row of Settings › Shortcuts shows a ghost "Clear" button after "Record" while a key is set
  and nothing is being recorded. It sets the row to "Not set" and removes the binding from `settings.toml`
  (`KeystrokeCapture::clear` reports an empty combo; `make_shortcut_on_change` reads it as `unbind_shortcut`).
  Push-to-talk can be cleared too; the transmit indicator then says "Push-to-talk: no key set" (existing text).
- The group description now reads: "Select Record, then press the key combination. Esc cancels and keeps the previous
  binding; Clear removes it. Shortcuts work only while the rumble window is in front. Function keys (such as F8) also
  work while you type a message; other shortcuts don't."
- **New action `ShortcutAction::ClearLog`, label "Clear chat log":** the last row of the Shortcuts page, unbound by
  default like every action but push-to-talk. It does what the log's context-menu "Clear" does (`ChatView::clear_log`,
  now `pub(crate)`): empties the scrollback, client-side only, no confirmation (as upstream's Clear). As every other
  binding it fires only while the main window has focus, and while typing only if it is a function key. Declared last
  in the enum, so the settings file of an earlier build still loads (a file written with this binding cannot be read
  by an older build, as for any new action).

## 4. F34 — roster empty state — `ui/roster.rs`

Until the roster has a channel, the list area shows a centred block instead of a blank sidebar
(`roster_empty_state`, a pure function of `ui::connection_status`):

| Connection status | Title | Text | Button |
| --- | --- | --- | --- |
| Idle, failed, lost | "Not connected" | "Connect to a server to see its channels and users." | "Connect…" (opens the Server List, like Server › Connect...) |
| Connecting | "Connecting to Home…" | "Channels and users appear here once you're connected." | none (Cancel is in the title bar) |
| Waiting for a certificate decision | "Waiting for you to trust the certificate of Home" | the same | none |
| Connected, channel list not yet received | "Joining the server…" | "Channels and users appear here in a moment." | none |

A failure's reason stays in the title bar (UX-03) and is not repeated here. The block is a `Group` named by the title
with the text as its description, since plain strings are not exposed. The text uses `muted_foreground` clamped to
4.5:1 on the sidebar. `RosterView` now observes the connection status itself (`_status_subscription`). The keyboard
list (F06) is not rendered while empty; the toolbar and transmit indicator stay.

## 5. Tests and gates

`cargo test -p rumble`: 583 → **590**, all green. `cargo clippy -p rumble --all-targets`: only the pre-existing
`enum_variant_names` on `chat/model.rs:87`.

| Test | Where | Proves |
| --- | --- | --- |
| `transport_tooltip_texts` (changed) | `ui/roster.rs` | every TCP state keeps its tooltip and gets the cable icon; no icon and no tooltip over UDP, confirmed or not; tones |
| `user_row_label_names_the_transport` (changed) | `ui/roster.rs` | no suffix over UDP; the TCP suffixes are unchanged; other rows never |
| `drive_connection_sends_no_udp_ping_on_a_legacy_session` (changed) | `net/bridge.rs` | a 1.4 server: no transport event at all |
| `drive_connection_reports_no_transport_on_a_legacy_session_under_force_tcp` (new) | `net/bridge.rs` | Force TCP on a 1.4 server reports nothing either |
| `every_bundled_theme_meets_the_minimums` (changed) | `ui/colors.rs` | the two remaining icon tones, every bundled theme |
| `a_message_is_named_by_sender_time_and_text` (new) | `ui/chat.rs` | channel, badge, private and notice names |
| `the_vad_bar_names_its_threshold` (new) | `ui/vu_meter.rs` | the VAD bar's name, clamped |
| `clear_unsets_the_binding_and_reports_an_empty_combo` (new, gpui) | `ui/keystroke_capture.rs` | Clear sets "Not set", reports once; nothing on an unset row |
| `the_clear_log_shortcut_clears_the_chat_log` (new, gpui) | `main.rs` | F12 bound to Clear chat log empties the log, also with the compose box focused |
| `the_empty_roster_says_what_is_going_on` (new) | `ui/roster.rs` | the four rows of the §4 table |
| `the_empty_state_shows_until_a_channel_arrives` (new, gpui) | `ui/roster.rs` | `roster-empty` is drawn without channels, `roster-list` replaces it once a channel exists |

Not tested automatically: the accessibility tree itself. GPUI's test platform has no AccessKit adapter
(`PlatformWindow::a11y_init` is a no-op there), so the tree is never built in tests; only the names are tested as
pure functions.

## 6. Deviations and limitations

- **F27 read two ways** (see §3): both the review's Clear button and a bindable "Clear chat log" were done.
- **Live announcements use a hook, not a dedicated API.** GPUI 0.3.15 has no `live` setter; the value is written on
  the element's own node from `a11y_synthetic_children`, which the kit's docs describe for synthetic children. If a
  later GPUI rebuilds the node after that hook, the log would stop announcing (the roles and names would remain).
- **Repeated identical messages:** each message is a new node, so it is announced even if its text repeats. A user or
  channel rename changes the names of older messages, which an adapter may announce again (AccessKit announces a
  name change under a live node).
- **The VU bars are `ProgressIndicator`, not `Meter`.** NVDA beeps for changing progress bars by default; the bars
  already were progress indicators before this STEP (unnamed), so this is not new, but a live check should confirm it
  is not disturbing at 50 updates per second.
- **Other plain text is still invisible to screen readers**: the transmit indicator under the roster toolbar, Settings
  descriptions, the title-bar status line. GPUI exposes only elements with a role; they need the same treatment
  (a role and a name, or the kit's `LiveRegion` for the status line). Not in this STEP's scope.
- **No announcement for the empty-state changes** (e.g. "Connecting to Home…"): the title bar's status is the place
  for that, and it is not a live region yet (previous item).

## 7. Needs a live check (no display here)

- The roster with UDP working: no icon on the own row; with UDP blocked (~25 s) the cable icon in the warning colour
  and its tooltip; under Force TCP the cable icon in the normal colour; on a 1.4 server no icon in either mode.
- Orca, NVDA and VoiceOver: "Messages, log" and each message's name when browsing; a new incoming message announced
  once, politely; own messages not announced; the VU bars' names and values (and NVDA's progress beeps).
- Settings › Shortcuts: the Clear button's place next to Record, the row turning "Not set", the new "Clear chat log"
  row; binding it to F12 and pressing it while typing.
- The empty roster: centred text in a narrow sidebar, the Connect… button opening (or focusing) the Server List, the
  text switching to "Connecting to …" and to the list once connected, and back to "Not connected" on disconnect.
